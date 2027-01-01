use crate::{
    RELEASE,
    app::{Controller, Queue, choice, log, progress},
};
use anyhow::{Context, Result, ensure};
use lm_packs::transfer as packs;
use lm_steam::{Incoming, Online, OnlineEvent, PeerNetwork, SteamId, protocol, reports};
use lm_worlds::transfer::TransferSession;
use std::{
    path::Path,
    sync::{Arc, atomic::Ordering, mpsc},
    thread,
    time::{Duration, Instant},
};
mod files;
mod network;
fn ask(tx: &Queue, world: bool, detail: String, stream: &lm_steam::PeerStream) -> bool {
    confirm(tx, world, detail, stream, None)
}
fn confirm(
    tx: &Queue,
    world: bool,
    detail: String,
    stream: &lm_steam::PeerStream,
    custom: Option<&'static str>,
) -> bool {
    let (answer, wait) = mpsc::sync_channel(1);
    let id = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let sequence = id.clone();
    let channel = stream.clone();
    let deadline = Instant::now()
        + Duration::from_secs(if custom.is_some() {
            45
        } else if world {
            90
        } else {
            120
        });
    let title = custom.unwrap_or(if world {
        "Принять мир от друга?"
    } else {
        "Принять сборку от друга?"
    });
    tx.post(move |app| {
        if app.closing || app.account.is_none() || channel.is_closed() || Instant::now() >= deadline
        {
            return Ok(());
        }
        app.ask(
            title,
            &detail,
            &["Принять", "Отказаться"],
            Some(usize::from(!world)),
            move |_, b| {
                let _ = answer.send(b == Some(0) && Instant::now() < deadline);
                Ok(())
            },
        );
        id.store(app.last_sequence(), Ordering::Release);
        Ok(())
    });
    while !stream.is_closed() && Instant::now() < deadline {
        let delay = deadline
            .saturating_duration_since(Instant::now())
            .min(Duration::from_millis(100));
        match wait.recv_timeout(delay) {
            Ok(true) if !stream.is_closed() => return true,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            _ => break,
        }
    }
    // Queue behind the original request so an expired prompt is also removed
    // when the UI was busy showing some other dialog at the deadline.
    tx.post(move |app| {
        let id = sequence.load(Ordering::Acquire);
        if id != 0 {
            app.dismiss_sequence(id);
        }
        Ok(())
    });
    false
}
fn report(tx: &Queue, world: Option<(u64, u64)>, text: &str, fraction: Option<f64>) {
    let p = if text.is_empty() {
        Default::default()
    } else {
        progress(text, fraction)
    };
    tx.post(move |a| {
        if let Some(bytes) = world {
            a.transfer_bytes = bytes;
            a.model.world_transfer = p
        } else {
            a.model.pack_transfer = p
        }
        Ok(())
    })
}

enum Operation {
    SendWorld,
    ReceiveWorld,
    SendPack,
    ReceivePack,
}
impl Controller {
    /// Preserve the published wire key while local files and reports continue
    /// to use the current installation directory.
    pub fn wire_presence(&self) -> lm_steam::Presence {
        let mut p = self.presence();
        if let Some(account) = &self.account {
            p.minecraft_uuid.clone_from(&account.uuid);
        }
        p.pack_name = wire_path(&self.catalog, &p.pack_name);
        p
    }
    pub fn start_network(&mut self, dll: &Path) -> Result<()> {
        let mut online = Online::start(dll, &self.mc.join("Personal"))?;
        online.restore_skin(&self.settings.skin_source(&self.mc));
        let events = online.take_events();
        let tx = self.tx.clone();
        thread::Builder::new()
            .name("steam-events".into())
            .spawn(move || {
                for event in events {
                    tx.post(move |app| app.network_event(event))
                }
            })?;
        self.service = Some(online);
        Ok(())
    }
    fn network_event(&mut self, event: OnlineEvent) -> Result<()> {
        if self.closing {
            return Ok(());
        }
        match event {
            OnlineEvent::Connected(account, network) => {
                let needs_reload = self.account.as_ref().is_none_or(|old| old.id != account.id);
                if self
                    .account
                    .as_ref()
                    .is_some_and(|old| old.id != account.id)
                {
                    self.cancel_transfers();
                }
                self.model.steam_hint.clone_from(&account.persona);
                self.bind_account(Some(account));
                self.network = Some(network);
                self.publish();
                let first_play = self.finish_steam_check();
                if needs_reload {
                    self.reload()?;
                }
                if let Some(editing_name) = first_play {
                    self.resume_first_play(editing_name)?;
                }
            }
            OnlineEvent::Offline(message) => {
                if self.finish_steam_check().is_some() {
                    self.notice("Включите Steam", &message);
                }
                self.model.steam_hint = message;
                self.bind_account(None);
                self.world_status = Default::default();
                self.network = None;
                self.peers.clear();
                self.model.peers.clear();
                self.model.diagnostic_peers.clear();
                self.model.unavailable_peers.clear();
                self.cancel_transfers();
            }
            OnlineEvent::Peers(peers) => {
                if self.account.is_none() {
                    return Ok(());
                }
                let title = |wire: &str| display_name(&self.catalog, &self.model.library, wire);
                let notices = self.notices.observe_with(&peers, title);
                self.model.unavailable_peers = peers
                    .iter()
                    .filter(|p| !p.compatible() || p.in_game() || p.presence.state == "preparing")
                    .map(|p| p.id.to_string())
                    .collect();
                self.model.peers = peers
                    .iter()
                    .map(|p| {
                        choice(
                            &p.id.to_string(),
                            &format!(
                                "{} - {}",
                                p.name(),
                                p.status_for(&title(&p.presence.pack_name))
                            ),
                        )
                    })
                    .collect();
                // 558 offers all recently seen friends for diagnostics. The
                // receiver checks the actual report protocol before accepting.
                self.model.diagnostic_peers = peers
                    .iter()
                    .map(|p| choice(&p.id.to_string(), &p.name()))
                    .collect();
                self.model.network.friends = self.model.diagnostic_peers.clone();
                self.peers = peers;
                for n in notices {
                    self.toast(n.title, n.body);
                }
            }
            OnlineEvent::Warning(message) => log(&self.mc, &format!("Steam: {message}")),
            OnlineEvent::Incoming(data) => self.incoming(data)?,
        }
        Ok(())
    }
    fn receiver(&self, peer: &str, diagnostic: bool) -> Result<(SteamId, PeerNetwork)> {
        ensure!(
            !self.closing && (diagnostic || !self.transfer_busy()),
            "Дождитесь окончания текущей операции."
        );
        let id = peer.parse::<SteamId>().map_err(anyhow::Error::msg)?;
        ensure!(
            self.peers
                .iter()
                .any(|p| p.id == id && selectable(p, diagnostic)),
            "Игрок сейчас недоступен"
        );
        Ok((
            id,
            files::outgoing(
                self.network.clone().context("Steam ещё не подключён.")?,
                self,
            ),
        ))
    }
    fn transfer_session(&self) -> Result<TransferSession> {
        let mut s = TransferSession::new(
            self.mc.clone(),
            self.context().context("Steam ещё не подключён.")?,
        );
        let tx = self.tx.clone();
        s.progress = lm_worlds::transfer::progress_lines(&self.mc, move |label, done, total| {
            report(
                &tx,
                Some((done, total)),
                label,
                (total > 0).then(|| done as f64 / total as f64),
            )
        });
        let catalog = self.catalog.clone();
        s.installation_path = Arc::new(move |name| local_path(&catalog, name).into());
        let catalog = self.catalog.clone();
        s.compatibility_path = Arc::new(move |name| wire_path(&catalog, name));
        Ok(s)
    }
    pub fn sync_waypoints(&mut self) {
        let (Some(network), Ok(session)) = (self.network.clone(), self.transfer_session()) else {
            return;
        };
        let Some(mut coordinator) = self.waypoints.take() else {
            return;
        };
        let (peers, tx) = (self.peers.clone(), self.tx.clone());
        let owner = session.context.steam_id;
        self.workers.spawn_blocking(move || {
            let result = coordinator.tick(&network, &peers, &session);
            // Only Steam presence and the worker token can change here.
            // Any transfer progress still uses the regular UI queue.
            tx.post_service(move |app| {
                app.waypoints = Some(coordinator);
                if app.model.running
                    && app.account.as_ref().is_some_and(|a| a.id == owner)
                    && let Ok(status) = result
                    && status != app.world_status
                {
                    app.world_status = status;
                    app.publish();
                }
            })
        });
    }
    fn transfer_busy(&self) -> bool {
        self.sending
            || self.model.preparing
            || self.model.running
            || self.model.busy
            || !self.catalog_ready
    }
    fn incoming(&mut self, mut data: Incoming) -> Result<()> {
        if self.account.is_none() || data.stream.is_closed() {
            return Ok(());
        }
        if data.persona.trim().is_empty() {
            data.persona = data.peer.to_string();
        }
        let (tx, mc, stop) = (self.tx.clone(), self.mc.clone(), self.stop.clone());
        let busy = self.transfer_busy();
        let mut receipt = 0;
        if let Some(slot) = [protocol::WORLD, protocol::PACK, protocol::REPORT]
            .iter()
            .position(|&p| p == data.protocol)
        {
            let (id, observer) = files::observe(self, slot, false);
            receipt = id;
            data.stream.observe(observer);
            if !data.stream.negotiated() {
                data.stream.trace(if self.model.network.auto_files {
                    "Steam: отправитель не согласовал автовыбор"
                } else {
                    "Steam: автовыбор отключён получателем"
                })
            }
        }
        match data.protocol.as_str() {
            protocol::NETWORK => self.network_request(data)?,
            protocol::REPORT => {
                self.workers.spawn_blocking(move || {
                    let result = reports::receive(
                        &mut data.stream,
                        data.peer,
                        &data.persona,
                        &data.first,
                        &mc.join("Personal"),
                    );
                    tx.post(move |a| {
                        files::finish(a, 2, receipt, result.is_ok());
                        match result {
                            Ok(path) => log(&a.mc, &format!("Получен отчёт: {}", path.display())),
                            Err(e) => log(&a.mc, &format!("Отчёт: {e}")),
                        }
                        Ok(())
                    });
                });
            }
            protocol::WAYPOINTS => {
                let s = self.transfer_session()?;
                self.workers.spawn_blocking(move || {
                    if let Err(e) = lm_worlds::waypoints::receive(
                        &mut data.stream,
                        data.peer,
                        &data.persona,
                        &data.first,
                        &s,
                    ) {
                        log(&mc, &format!("Метки: {e}"))
                    }
                });
            }
            protocol::PACK if busy => {
                self.workers.spawn_blocking(move || {
                    let _ = packs::busy(&mut data.stream, &data.first);
                });
            }
            protocol::WORLD => {
                let mut s = self.transfer_session()?;
                let (channel, queue) = (data.stream.clone(), tx.clone());
                let offer = serde_json::from_slice::<WorldOffer>(&data.first).unwrap_or_default();
                // A Probe only checks whether the receiver is free. Reserving the
                // slot here could reject the sender's immediately following Prepare.
                let reserve = offer.reserves_transfer(busy);
                s.confirm = Arc::new(move |_, persona, name| {
                    ask(&queue, true, offer.describe(persona, name), &channel)
                });
                s.available = Arc::new(move || !busy);
                if reserve {
                    self.sending = true;
                    self.tasks += 1;
                    self.transfer = Some(s.clone());
                    self.channels.push(data.stream.clone());
                }
                self.workers.spawn_blocking(move || {
                    let result = lm_worlds::transfer::receive(
                        &mut data.stream,
                        data.peer,
                        &data.persona,
                        &data.first,
                        &s,
                    );
                    if reserve {
                        tx.post(move |a| {
                            a.finish_transfer(Operation::ReceiveWorld, result.map_err(Into::into))
                        })
                    }
                });
            }
            protocol::PACK => {
                let (library, catalog) = (self.library.clone(), self.catalog.clone());
                self.sending = true;
                self.tasks += 1;
                self.channels.push(data.stream.clone());
                self.workers.spawn_blocking(move || {
                    let channel = data.stream.clone();
                    let mut declined = false;
                    let result = packs::accept_with_event(
                        &library,
                        &catalog,
                        &mut data.stream,
                        &data.first,
                        (
                            |name: &str, size| {
                                let accepted = ask(
                                    &tx,
                                    false,
                                    pack_offer(&data.persona, name, size),
                                    &channel,
                                );
                                if accepted {
                                    tx.post(|a| {
                                        a.model.pack_offers_accepted += 1;
                                        Ok(())
                                    });
                                } else {
                                    declined = true;
                                }
                                accepted
                            },
                            |name| {
                                // The pack is on disk even if the final Stored ACK
                                // fails. Preserve its membership independently.
                                tx.post(move |a| {
                                    a.member.add(&name);
                                    a.store_membership()
                                })
                            },
                        ),
                        &stop,
                        &|p| report(&tx, None, &p.message, p.fraction),
                    );
                    tx.post(move |a| {
                        a.finish_transfer(
                            Operation::ReceivePack,
                            if declined { Ok(()) } else { result },
                        )
                    });
                });
            }
            _ => (),
        }
        Ok(())
    }
    fn cancel_transfers(&mut self) {
        if let Some(s) = &self.transfer {
            s.cancel()
        }
        for stream in self.channels.drain(..) {
            stream.cancel()
        }
    }
    fn finish_transfer(&mut self, operation: Operation, result: Result<()>) -> Result<()> {
        let slot = usize::from(matches!(
            operation,
            Operation::SendPack | Operation::ReceivePack
        ));
        files::finish(self, slot, self.model.file_stats[slot].id, result.is_ok());
        self.tasks -= 1;
        self.sending = false;
        let world = self.transfer.take().and_then(|s| s.completed_world());
        self.channels.clear();
        self.transfer_bytes = (0, 0);
        self.model.world_transfer = Default::default();
        self.model.pack_transfer = Default::default();
        if let Err(e) = result {
            let title = match operation {
                Operation::SendWorld => "Передача мира прервалась",
                Operation::ReceiveWorld => "Не удалось получить мир",
                Operation::SendPack => "Не удалось передать сборку",
                Operation::ReceivePack => "Не удалось получить сборку",
            };
            log(&self.mc, &format!("{title}: {e:#}"));
            let detail = if matches!(operation, Operation::SendWorld) {
                format!(
                    "Если обрывается снова, попросите игрока не закрывать Steam и лаунчер и не запускать Minecraft во время передачи.\n\nПодробности: {e}"
                )
            } else {
                e.to_string()
            };
            self.notice(title, &detail);
            return Ok(());
        }
        if let Some((path, received)) = world {
            let id = path.to_string_lossy().into_owned();
            if received || self.model.selected_world == id {
                self.model.selected_world = if received { id } else { String::new() };
                self.settings.data["selectedWorldRelativePath"] =
                    self.model.selected_world.clone().into();
                self.settings.save()?;
            }
        }
        if !matches!(operation, Operation::ReceivePack) {
            self.reload()?
        }
        Ok(())
    }
    pub fn send_world(&mut self, id: String, peer: String) -> Result<()> {
        let (peer, network) = self.receiver(&peer, false)?;
        self.model.file_stats[0] = Default::default();
        let network = network.observe(files::observe(self, 0, true).1);
        let world = self
            .worlds
            .iter()
            .find(|w| w.relative_path.to_string_lossy() == id)
            .context("Мир не найден")?
            .clone();
        let mut session = self.transfer_session()?;
        let remote_hash = self
            .peers
            .iter()
            .find(|p| p.id == peer)
            .map(|p| p.presence.pack_hash.clone())
            .unwrap_or_default();
        let library = self.library.clone();
        let stop = self.stop.clone();
        let tx = self.tx.clone();
        self.sending = true;
        self.tasks += 1;
        self.transfer = Some(session.clone());
        self.workers.spawn_blocking(move || {
            // Local mods may have changed since selection. A missing or
            // unreadable hash is not a mismatch and cannot block a transfer.
            if known_hash(&remote_hash) && !session.context.build_relative_path.is_empty() {
                session.context.pack_hash = library
                    .pack_hash(&session.context.build_relative_path, &stop)
                    .unwrap_or_default();
                log_pack_difference(&session.minecraft, &session.context.pack_hash, &remote_hash);
            }
            let result = lm_worlds::transfer::send(&network, peer, &world.path, &session);
            tx.post(move |a| a.finish_transfer(Operation::SendWorld, result.map_err(Into::into)));
        });
        Ok(())
    }
    pub fn send_pack(&mut self, name: String, peer: String) -> Result<()> {
        ensure!(
            self.model.personal.iter().any(|p| p.id == name),
            "Можно передать только личную сборку"
        );
        let (peer, network) = self.receiver(&peer, false)?;
        self.model.file_stats[1] = Default::default();
        let network = network.observe(files::observe(self, 1, true).1);
        let (library, catalog, tx, stop) = (
            self.library.clone(),
            self.catalog.clone(),
            self.tx.clone(),
            self.stop.clone(),
        );
        self.sending = true;
        self.tasks += 1;
        let http = self.http.clone();
        let workers = self.workers.clone();
        self.workers.spawn_blocking(move || {
            let result = workers
                .block_on(library.ensure_descriptor(&name, &http, &stop))
                .and_then(|_| {
                    packs::send(&library, &catalog, &network, peer, &name, &stop, &|p| {
                        report(&tx, None, &p.message, p.fraction)
                    })
                });
            tx.post(move |a| a.finish_transfer(Operation::SendPack, result));
        });
        Ok(())
    }
    pub fn send_report(&mut self, peer: String, message: String) -> Result<()> {
        if self.reporting {
            return Ok(());
        }
        let (peer, network) = self.receiver(&peer, true)?;
        let account = self.account.clone().context("Steam ещё не подключён.")?;
        let (tx, mc, p) = (self.tx.clone(), self.mc.clone(), self.presence());
        let game = (!p.pack_name.is_empty())
            .then(|| {
                lm_io::safe_join(
                    &mc,
                    Path::new(&format!("Personal/Instances/{}", p.pack_name)),
                )
            })
            .transpose()?;
        let descriptor = lm_io::safe_join(&mc, Path::new(&format!("Packs/{}", p.pack_name)))
            .ok()
            .and_then(|path| lm_runtime::descriptor_summary(&path).ok())
            .unwrap_or_default();
        let friends = self.service.as_ref().map_or(0, Online::friend_count);
        let mut state = serde_json::json!({
            "launcher.state": p.state,
            "launcher.identityId": account.id.to_string(),
            "launcher.playerName": p.player_name,
            "game.running": flag(self.model.running),
            "game.preparing": flag(self.model.preparing),
            "game.version": descriptor.0,
            "game.profile": "",
            "pack.hash": p.pack_hash,
            "steam.id64": account.id.to_string(),
            "steam.persona": account.persona,
            "steam.availability": "Ready",
            "steam.friends": friends.to_string(),
            "steam.identityBound": "True",
            "steam.presenceProtocolVersion": protocol::PROTOCOL_VERSION.to_string(),
            "transfer.active": flag(self.transfer.is_some()),
            "transfer.bytesCurrent": self.transfer_bytes.0.to_string(),
            "transfer.bytesTotal": self.transfer_bytes.1.to_string(),
        });
        let refreshed = self.service.as_ref().and_then(Online::last_refresh);
        describe_peers(&mut state, &self.peers, refreshed);
        let env = serde_json::json!({
            "gameRunning": self.model.running,
            "steam": {"peerCount": self.peers.len(), "friendCount": friends, "availability": "Ready"},
            "runtimeState": state,
            "minecraftVersion": descriptor.0,
            "descriptorHash": descriptor.1,
            "packDisplayName": display_name(&self.catalog, &self.model.library, &p.pack_name),
        });
        let (receipt, observer) = files::observe(self, 2, true);
        let network = network.observe(observer);
        self.model.file_stats[2] = Default::default();
        self.reporting = true;
        self.workers.spawn_blocking(move || {
            let sent = reports::send(
                &network,
                peer,
                &reports::Report {
                    personal: &mc.join("Personal"),
                    game: game.as_deref(),
                    account: &account,
                    nickname: &p.player_name,
                    release: RELEASE,
                    pack_name: &p.pack_name,
                    pack_hash: &p.pack_hash,
                    message: &message,
                    environment: env,
                },
            );
            tx.post(move |app| {
                files::finish(app,2,receipt,sent.is_ok());
                app.reporting = false;
                match sent {
                    Ok(()) => {
                        app.model.reports_delivered += 1;
                        app.notice("Отчёт доставлен", "Лаунчер получателя подтвердил получение и сохранение отчёта.");
                    }
                    Err(e) => {
                        log(&app.mc, &format!("Отчёт: {e}"));
                        app.notice("Доставка отчёта не подтверждена",
                            "Не удалось получить подтверждение от получателя. Проверьте соединение и попробуйте отправить отчёт ещё раз.");
                    }
                }
                Ok(())
            })
        });
        Ok(())
    }
}

fn known_hash(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

pub(crate) fn log_pack_difference(mc: &Path, local: &str, remote: &str) {
    if known_hash(local) && known_hash(remote) && !local.eq_ignore_ascii_case(remote) {
        log(
            mc,
            "Pack hash mismatch (другая сборка). Передача мира разрешена.",
        );
    }
}

fn selectable(p: &lm_steam::Peer, diagnostic: bool) -> bool {
    diagnostic || (p.compatible() && !p.in_game() && p.presence.state != "preparing")
}

fn flag(value: bool) -> &'static str {
    if value { "True" } else { "False" }
}

fn describe_peers(
    state: &mut serde_json::Value,
    peers: &[lm_steam::Peer],
    refreshed: Option<std::time::SystemTime>,
) {
    let mut sorted: Vec<_> = peers.iter().collect();
    sorted.sort_unstable_by_key(|peer| peer.id);
    sorted.truncate(32);
    let observed = refreshed.map(|time| chrono::DateTime::<chrono::Utc>::from(time).to_rfc3339());
    let clamp = |text: &str| {
        let mut size = 0;
        text.chars()
            .take_while(|c| {
                size += c.len_utf16();
                size <= 128
            })
            .collect::<String>()
    };
    state["peer.count"] = sorted.len().to_string().into();
    for (i, peer) in sorted.into_iter().enumerate() {
        let key = |name: &str| format!("peer.{i}.{name}");
        state[key("steamId64")] = peer.id.to_string().into();
        state[key("personaName")] = clamp(&peer.persona).into();
        state[key("playerName")] = clamp(&peer.presence.player_name).into();
        let status = if peer.in_game() {
            "ingame"
        } else if peer.presence.state == "preparing" {
            "preparing"
        } else {
            "idle"
        };
        state[key("state")] = status.into();
        if let Some(observed) = &observed {
            state[key("lastSeenUtc")] = observed.clone().into();
        }
        state[key("diagnosticCompatible")] = flag(peer.supports_diagnostic_logs()).into();
    }
}

fn wire_path(catalog: &lm_packs::Catalog, name: &str) -> String {
    catalog
        .find(name)
        .and_then(|entry| entry.compatibility_path.clone())
        .unwrap_or_else(|| name.into())
}

fn local_path<'a>(catalog: &'a lm_packs::Catalog, name: &'a str) -> &'a str {
    catalog
        .find(name)
        .or_else(|| {
            catalog.packs.iter().find(|e| {
                e.legacy_relative_paths
                    .iter()
                    .any(|path| path.to_lowercase() == name.to_lowercase())
            })
        })
        .map_or(name, |e| e.relative_path.as_str())
}
fn display_name(catalog: &lm_packs::Catalog, cards: &[lm_desktop::Card], wire: &str) -> String {
    let local = local_path(catalog, wire);
    cards
        .iter()
        .find(|c| c.id == local && !c.name.trim().is_empty())
        .map_or_else(|| local.to_owned(), |c| c.name.clone())
}
#[derive(Default, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct WorldOffer {
    message_type: String,
    sender_name: String,
    sender_identity_name: String,
    size: u64,
}
impl WorldOffer {
    fn reserves_transfer(&self, busy: bool) -> bool {
        !busy && self.message_type != "Probe"
    }
    fn describe(&self, persona: &str, world: &str) -> String {
        // Display the Steam persona even when the peer supplies a nickname.
        let nickname = if self.sender_name.trim().is_empty() {
            &self.sender_identity_name
        } else {
            &self.sender_name
        };
        let sender = if nickname.trim().is_empty()
            || nickname == persona
            || !lm_steam::valid_saved_nickname(nickname)
        {
            persona.to_owned()
        } else {
            format!("{nickname} ({persona})")
        };
        let world = if world.trim().is_empty() {
            "мир"
        } else {
            world
        };
        let suffix = if self.size > 0 {
            format!(", примерно {:.0} МиБ.", self.size as f64 / 1048576.0)
        } else {
            ".".to_owned()
        };
        format!("{sender} передаёт вам мир «{world}»{suffix}")
    }
}
fn pack_offer(sender: &str, name: &str, size: u64) -> String {
    let size = format!("{:.1}", size as f64 / 1048576.0);
    let size = size.strip_suffix(".0").unwrap_or(&size).replace('.', ",");
    format!("{sender} предлагает сборку «{name}» ({size} МиБ).")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn report_offers_all_listed_friends_and_records_capabilities_separately() {
        let peers: Vec<_> = (1..=34)
            .rev()
            .map(|id| lm_steam::Peer {
                id: SteamId::new(76561198000000000 + id).unwrap(),
                persona: "Ж".repeat(140),
                presence: lm_steam::Presence {
                    player_name: "Ник".into(),
                    protocol_version: protocol::PROTOCOL_VERSION + 1,
                    ..Default::default()
                },
                outside: false,
            })
            .collect();
        assert!(selectable(&peers[0], true));
        assert!(!selectable(&peers[0], false));
        let mut state = serde_json::json!({});
        describe_peers(&mut state, &peers, Some(std::time::UNIX_EPOCH));
        assert_eq!(state["peer.count"], "32");
        assert_eq!(state["peer.0.steamId64"], "76561198000000001");
        assert_eq!(state["peer.0.personaName"], "Ж".repeat(128));
        assert_eq!(state["peer.0.diagnosticCompatible"], "False");
        assert_eq!(state["peer.0.lastSeenUtc"], "1970-01-01T00:00:00+00:00");
        assert!(state.get("peer.32.playerName").is_none());
    }
    #[test]
    fn probe_does_not_reserve_the_only_transfer_slot() {
        let mut offer: WorldOffer = serde_json::from_str(r#"{"messageType":"Probe"}"#).unwrap();
        assert!(!offer.reserves_transfer(false));
        offer.message_type = "Prepare".into();
        assert!(offer.reserves_transfer(false));
        assert!(!offer.reserves_transfer(true));
    }
    #[test]
    fn renamed_build_uses_three_distinct_names() {
        let mut c = lm_packs::Catalog::seed().unwrap();
        let entry = c.packs.first_mut().unwrap();
        entry.relative_path = "Current".into();
        entry.compatibility_path = Some("Legacy".into());
        entry.legacy_relative_paths = vec!["Legacy".into(), "Older".into()];
        let card = lm_desktop::Card {
            id: "Current".into(),
            name: "Заголовок".into(),
            ..Default::default()
        };
        assert_eq!(wire_path(&c, "Current"), "Legacy");
        assert_eq!(local_path(&c, "OLDER"), "Current");
        assert_eq!(display_name(&c, &[card], "Legacy"), "Заголовок");
        assert_eq!(wire_path(&c, "Личная"), "Личная");
    }
    #[test]
    fn consent_keeps_authenticated_name_and_558_size_format() {
        let mut offer = WorldOffer {
            sender_name: "Nick".into(),
            size: 3 << 20,
            ..Default::default()
        };
        assert_eq!(
            offer.describe("Steam", "Мир"),
            "Nick (Steam) передаёт вам мир «Мир», примерно 3 МиБ."
        );
        offer.size = 0;
        assert_eq!(
            offer.describe("Nick", "Мир"),
            "Nick передаёт вам мир «Мир»."
        );
        assert_eq!(
            pack_offer("Steam", "Игра", 1572864),
            "Steam предлагает сборку «Игра» (1,5 МиБ)."
        );
    }
}
