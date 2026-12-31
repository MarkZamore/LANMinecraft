use crate::{COMMIT, RELEASE, memory, native, settings::Settings};
use anyhow::{Context, Result, bail, ensure};
use lm_bootstrap::{Prepared, playtime, update};
use lm_desktop::{Action, Choice, Message, Model, Progress};
use lm_io::{Http, safe_join, write_atomic};
use lm_packs::{Catalog, Library, Membership};
use lm_steam::{Account, Online, Peer, PeerNetwork, Presence};
use lm_worlds::{WorldContext, WorldEntry};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Sender},
    },
    thread,
    time::{Duration, Instant},
};
use tokio::runtime::{Builder, Handle};
mod actions;
mod diagnostics;
mod launch;
mod library;
mod routes;
#[cfg(test)]
mod tests;

type Task = Box<dyn FnOnce(&mut Controller) -> Result<()> + Send>;
type Answer = Box<dyn FnOnce(&mut Controller, Option<usize>) -> Result<()> + Send>;
#[derive(Clone)]
pub(crate) struct Queue(Sender<Task>);
impl Queue {
    pub fn post(&self, work: impl FnOnce(&mut Controller) -> Result<()> + Send + 'static) {
        let _ = self.0.send(Box::new(move |app| {
            let result = work(app);
            app.changed = true;
            result
        }));
    }

    /// For service bookkeeping only. Do not clear a pending UI refresh.
    pub(crate) fn post_service(&self, work: impl FnOnce(&mut Controller) + Send + 'static) {
        let _ = self.0.send(Box::new(move |app| {
            work(app);
            Ok(())
        }));
    }
}
struct Prompt {
    message: Message,
    answer: Option<Answer>,
}

pub(crate) struct Controller {
    pub root: PathBuf,
    pub mc: PathBuf,
    pub http: Http,
    pub model: Model,
    pub settings: Settings,
    pub library: Library,
    pub catalog: Catalog,
    pub member: Membership,
    pub worlds: Vec<WorldEntry>,
    pub account: Option<Account>,
    pub network: Option<PeerNetwork>,
    pub peers: Vec<Peer>,
    watch: Option<Arc<AtomicBool>>,
    pub notices: lm_steam::notices::Notices,
    pub service: Option<Online>,
    pub tx: Queue,
    pub workers: Handle,
    pub stop: Arc<AtomicBool>,
    pub hash: String,
    pub game_version: String,
    resumed: Option<launch::Resumed>,
    pub transfer: Option<lm_worlds::transfer::TransferSession>,
    pub transfer_bytes: (u64, u64),
    pub waypoints: Option<lm_worlds::waypoints::Coordinator>,
    pub world_status: (String, String),
    pub channels: Vec<lm_steam::PeerStream>,
    pub sending: bool,
    pub reporting: bool,
    pub changed: bool,
    pub tasks: usize,
    pub closing: bool,
    pub generation: u64,
    pub startup: bool,
    pub trace: crate::startup::StartupTrace,
    pub launch_cancel: Arc<AtomicBool>,
    pub selection_cancel: Arc<AtomicBool>,
    pub memory_profile: memory::Profile,
    pub install: bool,
    pub target_version: u32,
    pub retry_seconds: u64,
    pub restart: bool,
    pub catalog_ready: bool,
    pub preset: bool,
    pub installed: bool,
    pub next_check: Instant,
    hide_maintenance: Option<Instant>,
    scan_error: Option<String>,
    prompts: std::collections::VecDeque<Prompt>,
    sequence: u64,
}
pub(crate) fn choice(id: &str, label: &str) -> Choice {
    Choice {
        id: id.into(),
        label: label.into(),
    }
}
fn skin_hint(game: &str) -> &'static str {
    let mut version = game.split('.');
    if version.next() == Some("1")
        && version
            .next()
            .and_then(|n| n.parse::<u32>().ok())
            .is_some_and(|n| n < 8)
    {
        "PNG 64x32, до 8 МБ."
    } else {
        "PNG 64x64 или 64x32, до 8 МБ."
    }
}
pub(crate) fn progress(text: &str, fraction: Option<f64>) -> Progress {
    Progress {
        caption: text.into(),
        fraction: Some(fraction.map_or(-1., |v| v.clamp(0., 1.) as f32)),
        dots: fraction.is_none(),
    }
}
pub(crate) fn log(mc: &Path, text: &str) {
    if let Ok(path) = safe_join(mc, Path::new("Personal/Logs/logs.log")) {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let safe = text.split('?').next().unwrap_or_default();
        if let Ok(mut file) = fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(
                file,
                "{} {}",
                chrono::Local::now().format("%Y-%m-%d %H:%M:%S"),
                safe
            );
        }
    }
}

fn load_controller(
    root: &Path,
    assets: &Path,
    background: &Path,
    running: bool,
    pending: bool,
    mut trace: crate::startup::StartupTrace,
) -> Result<(Controller, mpsc::Receiver<Task>)> {
    trace.mark("компоненты");
    let mc = safe_join(root, Path::new("Minecraft"))?;
    let personal = safe_join(&mc, Path::new("Personal"))?;
    crate::maintenance::prestart(&mc)?;
    let mut library = Library::new(root)?.with_assets(assets);
    let (mut settings, recovered) = if running {
        // A running game can still own the old world/instance names. Defer
        // recovery of malformed selections as well as directory changes.
        (Settings::open(&mc)?, None)
    } else {
        lm_worlds::recover(&mc)?;
        library.migrate_legacy_aliases()?;
        Settings::startup(&mc)?
    };
    trace.mark("настройки");
    if let Some(catalog) = lm_runtime::cached_steam_catalog(&mc, RELEASE.parse()?) {
        library = library.with_steam_catalog(catalog);
    }
    let catalog = library.cached_catalog()?;
    trace.mark("каталог из кеша");
    let mut member = settings.membership()?;
    if member.added_pack_relative_paths.is_none() {
        let paths = library
            .builds(&catalog, &member)?
            .into_iter()
            .filter(|b| !b.personal)
            .map(|b| b.relative_path)
            .collect();
        member.added_pack_relative_paths = Some(paths);
        settings.set_membership(&member)?;
    }
    let model = Model {
        release: RELEASE.parse()?,
        background: background.into(),
        placement: safe_join(&personal, Path::new("window-placement.json"))?,
        name: settings.get("playerName").to_owned(),
        memory_gb: settings.data["maxMemoryGb"].as_u64().unwrap_or(1) as u32,
        max_memory_gb: memory::max_heap(),
        recommended_gb: Some(memory::default_heap()),
        selected_pack: member.client_relative_path.clone(),
        selected_world: settings.get("selectedWorldRelativePath").into(),
        loading_library: true,
        network: routes::initial(&settings),
        steam_hint: "Подключение к Steam…".into(),
        running,
        play: Progress {
            caption: "Играть".into(),
            ..Default::default()
        },
        update: Progress {
            caption: if cfg!(feature = "self-update") {
                "Проверка обновлений".into()
            } else {
                format!("Версия {RELEASE}")
            },
            dots: cfg!(feature = "self-update"),
            ..Default::default()
        },
        ..Default::default()
    };
    let (sender, queue) = mpsc::channel::<Task>();
    let tx = Queue(sender);
    let notices = lm_steam::notices::Notices::new(&mc);
    let mut app = Controller {
        watch: None,
        notices,
        http: Http::with_limits(lm_io::Limits::for_path(&mc))?,
        root: root.into(),
        mc,
        model,
        settings,
        library,
        catalog,
        member,
        worlds: vec![],
        account: None,
        network: None,
        peers: vec![],
        service: None,
        tx,
        workers: Handle::current(),
        stop: Arc::default(),
        hash: String::new(),
        game_version: String::new(),
        resumed: None,
        transfer: None,
        transfer_bytes: (0, 0),
        waypoints: Some(Default::default()),
        world_status: Default::default(),
        channels: vec![],
        sending: false,
        reporting: false,
        changed: true,
        tasks: 0,
        closing: false,
        generation: 0,
        startup: true,
        trace,
        launch_cancel: Arc::default(),
        selection_cancel: Arc::default(),
        memory_profile: memory::Profile::default(),
        install: pending,
        target_version: 0,
        retry_seconds: 5,
        restart: pending,
        catalog_ready: false,
        preset: false,
        installed: false,
        next_check: Instant::now(),
        hide_maintenance: None,
        scan_error: None,
        prompts: Default::default(),
        sequence: 0,
    };
    if let Some(name) = recovered {
        let message = format!(
            "Файл настроек повреждён. Лаунчер использует начальные настройки. Исходный файл сохранён в Minecraft\\Personal\\Backups\\{name}."
        );
        log(&app.mc, &message);
        app.notice("Восстановление настроек", &message);
    }
    Ok((app, queue))
}

fn run(
    root: &Path,
    prepared: Prepared,
    live: Vec<lm_runtime::GameSession>,
    pending: bool,
    trace: crate::startup::StartupTrace,
) -> Result<()> {
    let (mut app, queue) = load_controller(
        root,
        &prepared.assets,
        &prepared.background,
        !live.is_empty(),
        pending,
        trace,
    )?;
    let (updates, models) = mpsc::channel();
    let tx = app.tx.clone();
    let model = app.model.clone();
    let personal = safe_join(&app.mc, Path::new("Personal"))?;
    let worker = thread::Builder::new()
        .name("launcher".into())
        .spawn(move || -> Result<()> {
            let _enter = app.workers.clone();
            let _runtime = _enter.enter();
            app.http.limits().set_playing(app.model.running);
            let _ = lm_steam::reports::prune(&personal);
            log(&app.mc, &format!("LANMinecraft {RELEASE} {COMMIT}"));
            if let Err(e) = app.start_network(&prepared.steam_dll) {
                app.model.steam_hint = e.to_string();
                log(&app.mc, &format!("{e:#}"))
            }
            app.trace.mark("сервисы");
            if let Err(e) = app.start_library() {
                app.failure(e)
            }
            app.load_history();
            if !live.is_empty() {
                app.resume(live);
            }
            let mut last = Instant::now() - Duration::from_secs(1);
            loop {
                if app.closing && app.tasks == 0 {
                    let _ = updates.send(app.model.clone());
                    break;
                }
                // A stream of download or network messages can prevent a
                // receive timeout for minutes. Service timers independently.
                if !app.closing && app.next_check <= Instant::now() {
                    app.tick();
                    app.next_check = Instant::now() + Duration::from_secs(2);
                }
                if app
                    .hide_maintenance
                    .is_some_and(|until| Instant::now() >= until)
                {
                    app.model.maintenance.clear();
                    app.hide_maintenance = None;
                    app.changed = true;
                }
                if app.changed && (last.elapsed() >= Duration::from_millis(30) || app.model.close) {
                    app.refresh();
                    if updates.send(app.model.clone()).is_err() && !app.closing {
                        app.close();
                    }
                    app.changed = app.model.message.as_ref().is_some_and(|p| p.toast)
                        && !app.prompts.is_empty();
                    last = Instant::now();
                }
                let delay = if app.changed {
                    Duration::from_millis(30).saturating_sub(last.elapsed())
                } else if app.closing {
                    Duration::from_secs(2)
                } else {
                    app.next_check.saturating_duration_since(Instant::now())
                };
                let delay = app.hide_maintenance.map_or(delay, |until| {
                    delay.min(until.saturating_duration_since(Instant::now()))
                });
                match queue.recv_timeout(delay) {
                    Ok(work) => {
                        if let Err(error) = work(&mut app) {
                            app.failure(error)
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(_) => break,
                }
            }
            app.service.take();
            if app.install && !app.model.running && lm_runtime::live_sessions(&app.mc)?.is_empty() {
                update::install(&app.root, COMMIT, app.restart)?;
            }
            drop(prepared);
            Ok(())
        })?;
    let input = tx.clone();
    let result = lm_desktop::run_with(
        model,
        move |action| input.post(move |app| app.action(action)),
        models,
    )
    .map_err(anyhow::Error::msg);
    // Closing is idempotent. A failed window creation can skip WM_CLOSE.
    tx.post(|app| app.action(Action::Close));
    worker
        .join()
        .map_err(|_| anyhow::anyhow!("Ошибка рабочего потока"))??;
    result
}

pub fn desktop(
    root: &Path,
    prepared: Prepared,
    live: Vec<lm_runtime::GameSession>,
    pending: bool,
    trace: crate::startup::StartupTrace,
) -> Result<()> {
    let count = std::thread::available_parallelism()
        .map_or(2, usize::from)
        .clamp(2, 4);
    let rt = Builder::new_multi_thread()
        .worker_threads(count)
        .max_blocking_threads(20)
        .thread_keep_alive(Duration::from_secs(4))
        .thread_name("launcher-io")
        .enable_all()
        .build()?;
    let _guard = rt.enter();
    let result = run(root, prepared, live, pending, trace);
    drop(_guard);
    rt.shutdown_timeout(Duration::from_secs(4));
    result
}

impl Controller {
    pub fn close(&mut self) {
        self.watch_network(false);
        self.closing = true;
        self.model.close = true;
        self.stop.store(true, Ordering::Release);
        self.launch_cancel.store(true, Ordering::Release);
        self.selection_cancel.store(true, Ordering::Release);
        if let Some(service) = &self.service {
            service.shutdown();
        }
        if let Some(s) = &self.transfer {
            s.cancel()
        }
        for channel in self.channels.drain(..) {
            channel.cancel()
        }
        self.prompts.clear();
    }
    pub fn last_sequence(&self) -> u64 {
        self.sequence
    }
    pub fn dismiss_sequence(&mut self, id: u64) {
        self.prompts.retain(|p| p.message.sequence != id);
    }
    pub fn ask(
        &mut self,
        title: &str,
        detail: &str,
        buttons: &[&str],
        default: Option<usize>,
        answer: impl FnOnce(&mut Self, Option<usize>) -> Result<()> + Send + 'static,
    ) {
        if self.closing {
            return;
        }
        self.sequence += 1;
        let m = Message {
            sequence: self.sequence,
            title: title.into(),
            detail: detail.into(),
            toast: false,
            buttons: buttons.iter().map(|s| s.to_string()).collect(),
            default_button: default,
        };
        self.prompts.push_back(Prompt {
            message: m,
            answer: Some(Box::new(answer)),
        });
    }
    pub fn notice(&mut self, title: &str, text: &str) {
        self.ask(title, text, &[], None, |_, _| Ok(()))
    }
    pub fn toast(&mut self, title: String, detail: String) {
        self.sequence += 1;
        self.prompts.push_back(Prompt {
            message: Message {
                sequence: self.sequence,
                title,
                detail,
                toast: true,
                ..Default::default()
            },
            answer: None,
        });
    }
    pub fn failure(&mut self, err: anyhow::Error) {
        if self.closing {
            return;
        }
        log(&self.mc, &format!("{err:#}"));
        self.notice("LANMinecraft", &format!("{err:#}"));
    }
    pub fn tick(&mut self) {
        if self.model.running {
            self.refresh_times();
            self.sync_waypoints()
        }
        if self.catalog_ready && !self.model.preparing && !self.model.busy && !self.sending {
            let error = self.refresh_disk().err().map(|e| format!("{e:#}"));
            if error != self.scan_error {
                if let Some(e) = &error {
                    log(&self.mc, &format!("Списки сборок и миров: {e}"));
                }
                self.scan_error = error;
            }
        }
    }
    fn refresh(&mut self) {
        let m = &mut self.model;
        m.message = self.prompts.front().map(|prompt| prompt.message.clone());
        if m.message.as_ref().is_some_and(|p| p.toast) {
            self.prompts.pop_front();
        }
        self.refresh_permissions();
    }
    // Model snapshots are rate limited. Commands queued between two frames
    // must still observe the latest game and transfer state.
    fn refresh_permissions(&mut self) {
        let m = &mut self.model;
        let available = !m.busy && !m.preparing && !m.running && !self.sending && !self.closing;
        let online = self.account.is_some() && self.network.is_some();
        let ready = self.catalog_ready && !m.checking_pack && m.play_hint.is_empty();
        m.can_play = available && online && ready && !m.network.busy && !m.selected_pack.is_empty();
        if !m.preparing && !m.running {
            m.play.caption = if !ready && !m.selected_pack.is_empty() {
                if self.startup || m.checking_pack {
                    "Проверка сборки"
                } else {
                    "Сборка недоступна"
                }
            } else {
                "Играть"
            }
            .into();
        }
        m.can_change_library = available && self.catalog_ready;
        m.selected_pack_installed = self.installed;
        m.can_remove_pack = m.can_change_library && self.installed;
        m.can_send_pack = available && online && !m.personal.is_empty() && !m.peers.is_empty();
        m.can_send_world = available && online && !m.worlds.is_empty() && !m.peers.is_empty();
        m.can_send_report = !self.reporting && online && !m.diagnostic_peers.is_empty();
        m.can_update = self.install && !self.restart;
        m.can_preset = self.preset && available;
    }
    pub fn presence(&self) -> Presence {
        Presence {
            player_name: self.model.name.clone(),
            pack_hash: self.hash.clone(),
            pack_name: self.model.selected_pack.clone(),
            world_id: self.world_status.0.clone(),
            waypoints: self.world_status.1.clone(),
            state: if self.model.running {
                "ingame"
            } else if self.model.preparing {
                "preparing"
            } else {
                "idle"
            }
            .to_owned(),
            release: self.model.release,
            ..Default::default()
        }
    }
    pub fn publish(&self) {
        if let Some(service) = &self.service
            && self.account.is_some()
        {
            service.publish(self.wire_presence())
        }
    }
    pub fn context(&self) -> Option<WorldContext> {
        Some(WorldContext {
            build_name: self.model.selected_pack.clone(),
            build_relative_path: self.model.selected_pack.clone(),
            pack_hash: self.hash.clone(),
            minecraft_version: self.game_version.clone(),
            steam_id: self.account.as_ref()?.id,
            identity_name: self.model.name.clone(),
        })
    }
}
