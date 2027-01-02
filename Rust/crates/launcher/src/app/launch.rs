use super::*;
use captions::{Captions, Event};
use lm_packs::PreparedPack;
use lm_runtime::{GameSession, LaunchRequest, RunningGame};
use lm_worlds::WorldSession;
use tokio::sync::oneshot;

mod captions;

/// A running Java process may belong to a pack other than the one in
/// settings.json. Only a unique process verified by live_sessions can own
/// the advertised pack while the launcher is attached to an existing game.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum Resumed {
    Unknown,
    One {
        pid: u32,
        started: chrono::DateTime<chrono::Utc>,
        pack: String,
    },
}

impl Resumed {
    pub(super) fn identify(live: &[GameSession]) -> Self {
        match live {
            [game] => Self::One {
                pid: game.process_id,
                started: game.started_utc,
                pack: game.pack_relative_path.clone(),
            },
            _ => Self::Unknown,
        }
    }
}

fn playtime_key<'a>(catalog: &'a Catalog, name: &str, pack: &PreparedPack) -> Option<&'a str> {
    let entry = catalog.find(name)?;
    let source = pack.source.as_ref()?.key();
    if playtime::valid_key(&entry.source.repo)
        && std::iter::once(&entry.source)
            .chain(&entry.legacy_sources)
            .any(|s| s.key().eq_ignore_ascii_case(&source))
    {
        Some(&entry.source.repo)
    } else {
        None
    }
}

struct Started {
    game: RunningGame,
    skin_editor: Option<skin_editor::Session>,
    worlds: WorldSession,
    pack: PreparedPack,
    heap: u32,
    context: WorldContext,
}

// Both a normal wait and an out-of-memory report come after the child
// signalled. A stale or temporarily unreadable session file cannot undo that.
// On an actual wait error, keep the pack protected and retry the live check.
async fn confirm_exit(
    status: &Result<lm_runtime::GameExit>,
    mut closed: impl FnMut() -> Result<bool>,
) {
    if status.is_ok()
        || status
            .as_ref()
            .is_err_and(|e| e.is::<lm_runtime::MemoryIssue>())
    {
        return;
    }
    while !matches!(closed(), Ok(true)) {
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

#[tokio::test]
async fn play_priority_exit_trusts_child_and_retries_unreadable_sessions_on_wait_error() {
    use std::os::windows::process::ExitStatusExt;
    let exited = Ok(lm_runtime::GameExit {
        status: std::process::ExitStatus::from_raw(1),
        ended_after_shutdown: false,
    });
    confirm_exit(&exited, || panic!("confirmed exit consulted stale data")).await;
    let oom = Err(anyhow::anyhow!("failed").context(lm_runtime::MemoryIssue::Heap(4)));
    confirm_exit(&oom, || panic!("confirmed OOM consulted stale data")).await;
    let mut checks = [Err(anyhow::anyhow!("session locked")), Ok(false), Ok(true)].into_iter();
    confirm_exit(&Err(anyhow::anyhow!("wait failed")), || {
        checks.next().unwrap()
    })
    .await;
    assert!(checks.next().is_none());
}

fn direct_args(
    adapter: &crate::net_adapters::Adapter,
    allow_steam: bool,
    exe: &Path,
) -> Result<Vec<String>> {
    let bind = match adapter.ip {
        std::net::IpAddr::V6(ip) if ip.is_unicast_link_local() => format!("{ip}%{}", adapter.index),
        ip => ip.to_string(),
    };
    let name = adapter.name.trim();
    ensure!(
        !name.is_empty() && !name.chars().any(char::is_control),
        "Некорректное название сети"
    );
    Ok(vec![
        format!("-Dlanminecraft.route={name}"),
        format!("-Dlanminecraft.allowSteam={allow_steam}"),
        format!("-Dlanminecraft.bind={bind}"),
        format!("-Dlanminecraft.exe={}", exe.display()),
    ])
}
#[test]
fn scoped_address_uses_the_selected_local_interface() {
    let selected = crate::net_adapters::Adapter {
        id: "id".into(),
        name: "Сеть 2".into(),
        ip: "fe80::3".parse().unwrap(),
        index: 7,
    };
    assert_eq!(
        direct_args(&selected, false, Path::new("C:/Игры 2/app.exe")).unwrap(),
        [
            "-Dlanminecraft.route=Сеть 2",
            "-Dlanminecraft.allowSteam=false",
            "-Dlanminecraft.bind=fe80::3%7",
            "-Dlanminecraft.exe=C:/Игры 2/app.exe"
        ]
    );
}

struct Job {
    route: Option<crate::net_adapters::Adapter>,
    allow_steam: bool,
    tx: Queue,
    mc: PathBuf,
    http: Http,
    library: Library,
    catalog: Catalog,
    name: String,
    account: Account,
    cancel: Arc<AtomicBool>,
}
impl Job {
    async fn start(mut self) -> Result<Started> {
        if let Some(adapter) = self.route.as_mut() {
            let all = crate::net_adapters::list()?;
            *adapter = adapter.game_choice(&all).resolve(&all)?;
            adapter.check()?;
        }
        let captions = Captions::new(self.tx.clone());
        let pack = self
            .library
            .prepare(
                &self.catalog,
                &self.name,
                &self.http,
                &|p| captions.send(Event::Pack(p)),
                &self.cancel,
            )
            .await?;
        let (request, reply) = oneshot::channel();
        let warning = pack.warning.clone();
        let id = self.account.id;
        let cancel = self.cancel.clone();
        self.tx.post(move |app| {
            if let Some(info) = warning {
                log(&app.mc, &info);
                app.notice("Сборка", &info);
            }
            if let Some((nickname, heap)) = app.launch_parameters(id, &cancel) {
                let _ = request.send((nickname, heap, app.model.release));
            }
            Ok(())
        });
        let (mut nickname, mut heap, release) = reply
            .await
            .context("Steam закрылся или выполнен выход из аккаунта.")?;
        ensure!(
            lm_steam::valid_saved_nickname(&nickname),
            "Укажите никнейм в настройках"
        );
        ensure!(!self.cancel.load(Ordering::Acquire), "Запуск отменён");
        let skin_editor = skin_editor::Session::for_pack(&self.mc, &pack.pack_dir, id)?;
        let (prepared, context) = loop {
            let context = WorldContext {
                build_name: self.name.clone(),
                build_relative_path: self.name.clone(),
                pack_hash: pack.hash.clone(),
                minecraft_version: pack.descriptor.minecraft_version.clone(),
                steam_id: id,
                identity_name: nickname.clone(),
            };
            let mut req = LaunchRequest::new(
                &self.mc,
                &pack.pack_dir,
                &pack.instance_dir,
                &nickname,
                &self.account.uuid,
                id.get(),
                heap,
            );
            req.access_token = lm_steam::session_token(id, &nickname);
            if let Some(adapter) = &self.route {
                adapter.check()?;
                req.extra_jvm = direct_args(adapter, self.allow_steam, &std::env::current_exe()?)?;
                req.extra_jvm
                    .push(format!("-Dlanminecraft.packHash={}", pack.hash));
            }
            if let Some(editor) = &skin_editor {
                req.extra_jvm.push(editor.argument());
            }
            req.release = release;
            req.http = Some(self.http.clone());
            req.cancel = self.cancel.clone();
            req.environment = pack.prepare_ai(&self.mc.join("Personal/Home"))?;
            captions.send(Event::Preparing);
            let runtime = self.mc.join("Launcher/.shared-runtime.lock");
            let priority = lm_packs::launch_priority(&runtime, &self.cancel).await?;
            let prepared = lm_runtime::prepare(req, |p| captions.send(Event::Runtime(p))).await?;
            drop(priority);
            let (ready, confirmed) = oneshot::channel();
            let cancel = self.cancel.clone();
            self.tx.post(move |app| {
                if let Some(parameters) = app.launch_parameters(id, &cancel) {
                    let _ = ready.send(parameters);
                }
                Ok(())
            });
            let latest = confirmed.await.context("Изменился аккаунт Steam")?;
            if let Some(adapter) = &self.route {
                adapter.check().context(
                    "Сеть изменилась во время запуска. Проверьте подключение и повторите запуск.",
                )?;
            }
            if latest.0 == nickname && latest.1 == heap {
                break (prepared, context);
            }
            // Keep the verified pack snapshot. Recreate only JVM arguments and
            // the associated runtime state if the user edited them during download.
            drop(prepared);
            (nickname, heap) = latest;
            ensure!(!self.cancel.load(Ordering::Acquire), "Запуск отменён");
        };
        if let Some(advice) = memory::Profile::read(&self.mc, &self.name).launch_warning(heap) {
            log(&self.mc, &advice);
            self.tx.post(move |app| {
                if !app.closing && app.model.preparing {
                    app.toast("Память игры".into(), advice);
                }
                Ok(())
            });
        }
        ensure!(!self.cancel.load(Ordering::Acquire), "Запуск отменён");
        let mut worlds = lm_worlds::prepare_launch(&self.mc, &pack.instance_dir, &context)?;
        for warning in worlds.model_reset_warnings() {
            log(&self.mc, warning);
        }
        ensure!(!self.cancel.load(Ordering::Acquire), "Запуск отменён");
        worlds.mark_started();
        let start = playtime::timestamp().ok();
        let game = prepared.start().await?;
        if let (Some(start), Some(key)) = (start, playtime_key(&self.catalog, &self.name, &pack)) {
            match playtime::observe(game.id(), key, start, false) {
                Ok(child) => {
                    drop(child);
                    if let Err(e) = game.mark_playtime_ready(key) {
                        log(&self.mc, &format!("Учёт времени: {e:#}"))
                    }
                }
                Err(e) => log(&self.mc, &format!("Учёт времени: {e:#}")),
            }
        }
        Ok(Started {
            game,
            skin_editor,
            worlds,
            pack,
            heap,
            context,
        })
    }
}

impl Controller {
    pub(crate) fn bind_account(&mut self, account: Option<Account>) {
        if self.account.as_ref().map(|a| a.id) != account.as_ref().map(|a| a.id) {
            let n = &mut self.model.network;
            n.friends.clear();
            n.received = None;
            n.share_busy = false;
            n.probe_busy = false;
            n.share_status.clear();
            n.probe_status.clear();
        }
        self.model.steam_name = account.as_ref().map(|a| a.persona.clone());
        if account.is_none() {
            self.launch_cancel.store(true, Ordering::Release);
        }
        self.account = account;
    }

    // The account which requested Play must still own the session both
    // after the pack is ready and after preparing the JVM.
    pub(super) fn launch_parameters(
        &self,
        owner: lm_steam::SteamId,
        cancel: &AtomicBool,
    ) -> Option<(String, u32)> {
        if self.closing || cancel.load(Ordering::Acquire) || self.account.as_ref()?.id != owner {
            return None;
        }
        Some((self.nickname(), self.model.memory_gb))
    }

    pub fn nickname(&self) -> String {
        if self.model.name.is_empty() {
            self.account
                .as_ref()
                .map(|a| lm_steam::nickname_from_persona(&a.persona))
                .unwrap_or_default()
        } else {
            self.model.name.clone()
        }
    }
    pub(super) fn play(&mut self, editing_name: bool) -> Result<()> {
        ensure!(
            lm_runtime::live_sessions(&self.mc)?.is_empty(),
            "Игра уже запущена"
        );
        let account = self.account.clone().context("Включите Steam")?;
        if editing_name || self.model.name.is_empty() {
            let name = lm_steam::nickname_from_persona(&account.persona);
            ensure!(
                !name.is_empty(),
                "Не удалось взять никнейм из Steam. Придумайте и сохраните никнейм."
            );
            self.commit_name(&name)?;
        }
        self.launch_cancel = Arc::default();
        ensure!(
            !self.model.network.busy,
            "Дождитесь окончания проверки сети"
        );
        let job = Job {
            route: serde_json::from_value(self.settings.data["lanRoute"].clone())
                .context("Выберите сетевое подключение заново")?,
            allow_steam: self.settings.data["lanAllowSteam"]
                .as_bool()
                .unwrap_or(true),
            tx: self.tx.clone(),
            mc: self.mc.clone(),
            library: self.library.clone(),
            catalog: self.catalog.clone(),
            http: self.http.clone(),
            account,
            name: self.model.selected_pack.clone(),
            cancel: self.launch_cancel.clone(),
        };
        self.model.preparing = true;
        self.model.play = progress("Проверка сборки", None);
        self.publish();
        self.tasks += 1;
        let tx = self.tx.clone();
        let runtime = self.workers.clone();
        let handle = self
            .workers
            .spawn_blocking(move || runtime.block_on(job.start()));
        self.workers.spawn(async move {
            let result = handle.await.map_err(anyhow::Error::from).and_then(|r| r);
            tx.post(move |app| {
                app.tasks -= 1;
                app.model.preparing = false;
                app.model.play = Progress {
                    caption: "Играть".into(),
                    ..Default::default()
                };
                match result {
                    Ok(started) => app.monitor(started),
                    Err(error) => return app.launch_failed(error),
                }
                Ok(())
            });
        });
        Ok(())
    }
    fn monitor(&mut self, started: Started) {
        let Started {
            game,
            skin_editor,
            worlds,
            pack,
            heap,
            context,
        } = started;
        self.skin_editor = skin_editor;
        self.hash.clone_from(&context.pack_hash);
        self.game_version.clone_from(&context.minecraft_version);
        self.model.running = true;
        self.preset_status();
        self.http.limits().set_playing(true);
        self.publish();
        let (tx, mc) = (self.tx.clone(), self.mc.clone());
        let pid = game.id();
        self.workers.spawn(async move {
            let start = Instant::now();
            let mut session = memory::Session::default();
            let mut interval = tokio::time::interval(Duration::from_secs(30));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let wait = game.wait_report();
            tokio::pin!(wait);
            let status = loop {
                tokio::select! {
                    result=&mut wait=>break result,
                    _=interval.tick()=>session.sample(pid)
                }
            };
            confirm_exit(&status, || {
                lm_runtime::live_sessions(&mc).map(|s| s.iter().all(|g| g.process_id != pid))
            }).await;
            session.finish(
                &mc,
                &context.build_relative_path,
                heap,
                (start.elapsed().as_secs() / 60) as u32,
            );
            if let Err(e) = worlds.stamp_closed() {
                log(&mc, &format!("Профили мира: {e}"))
            }
            drop(pack);
            tx.post(move |app| {
                app.exited()?;
                let exit = match status {
                    Ok(result)=>result,
                    Err(error)=>return app.game_failure(error),
                };
                if exit.ended_after_shutdown {
                    log(&app.mc,"Minecraft закончил работу, оставшийся процесс Java завершён после ожидания.");
                    return Ok(());
                }
                let exit=exit.status;
                ensure!(
                    exit.success(),
                    "Minecraft завершился с ошибкой ({exit}). Подробности в журнале игры."
                );
                Ok(())
            });
        });
    }
    fn game_failure(&mut self, error: anyhow::Error) -> Result<()> {
        if let Some(issue) = error.downcast_ref::<lm_runtime::MemoryIssue>() {
            log(&self.mc, &format!("{error:#}"));
            if !self.closing {
                self.notice(issue.heading(), &issue.to_string());
            }
            Ok(())
        } else {
            Err(error)
        }
    }
    pub(super) fn launch_failed(&mut self, error: anyhow::Error) -> Result<()> {
        self.publish();
        if self.restart_after_launch()? {
            log(&self.mc, &format!("{error:#}"));
            return Ok(());
        }
        if let Err(reload) = self.reload() {
            log(&self.mc, &format!("{reload:#}"));
        }
        self.game_failure(error)
    }
    fn restart_after_launch(&mut self) -> Result<bool> {
        if self.closing
            || !self.install
            || !self.restart
            || self.model.running
            || self.model.preparing
        {
            return Ok(false);
        }
        let active = lm_runtime::live_sessions(&self.mc)?;
        if active.is_empty() {
            self.close();
            return Ok(true);
        }
        self.model.running = true;
        self.http.limits().set_playing(true);
        self.resume(active);
        Ok(false)
    }
    pub(super) fn exited(&mut self) -> Result<()> {
        self.poll_skin_editor();
        self.skin_editor = None;
        self.world_status = Default::default();
        self.model.running = false;
        let resumed = self.resumed.take().is_some();
        if resumed {
            self.selection_cancel.store(true, Ordering::Release);
            self.model.selected_pack.clear();
            self.hash.clear();
            self.game_version.clear();
        }
        self.http.limits().set_playing(false);
        self.publish();
        if self.restart_after_launch()? {
            return Ok(());
        }
        if resumed {
            let was_ready = self.catalog_ready;
            self.catalog_ready = false;
            lm_worlds::recover(&self.mc)?;
            self.library.migrate_legacy_aliases()?;
            if was_ready {
                self.library.rename_packs(&self.catalog)?;
            }
            self.settings = Settings::open(&self.mc)?;
            self.member = self.settings.membership()?;
            self.catalog_ready = was_ready;
        }
        self.reload()?;
        self.select_current();
        Ok(())
    }
    pub(super) fn show_resumed(&mut self) -> bool {
        let Some(binding) = &self.resumed else {
            return false;
        };
        self.model.packs.clear();
        self.model.selected_pack.clear();
        self.installed = false;
        if let Resumed::One { pack, .. } = binding {
            // A hidden pack is visible only while it is running. Neither
            // membership nor the user's saved next choice changes here.
            self.model.packs.push(choice(pack, pack));
            self.model.selected_pack.clone_from(pack);
            self.installed = true;
        }
        true
    }
    fn bind_resumed(&mut self, binding: Resumed) {
        self.resumed = Some(binding);
        self.world_status = Default::default();
        self.show_resumed();
        self.select_current();
    }
    pub(super) fn resume(&mut self, live: Vec<GameSession>) {
        let (tx, mc) = (self.tx.clone(), self.mc.clone());
        let mut binding = Resumed::identify(&live);
        self.bind_resumed(binding.clone());
        for session in &live {
            if let Some(key) = &session.playtime_repository
                && let Ok(start) = playtime::timestamp()
            {
                let _ = playtime::observe(session.process_id, key, start, true);
            }
        }
        self.workers.spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(2)).await;
                let active = match lm_runtime::live_sessions(&mc) {
                    Ok(games) if games.is_empty() => {
                        tx.post(Self::exited);
                        break;
                    }
                    Ok(games) => Resumed::identify(&games),
                    Err(_) => Resumed::Unknown,
                };
                if active != binding {
                    binding = active.clone();
                    tx.post(move |app| {
                        if !app.closing && app.resumed.is_some() {
                            app.bind_resumed(active);
                        }
                        Ok(())
                    });
                }
            }
        });
    }
}
