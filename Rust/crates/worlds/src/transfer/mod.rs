//! Version 12 handover. Sending promotes the source to escrow only after
//! checking every digest, and retires it only after a matching final ACK.
use crate::*;
use lm_steam::{
    PeerNetwork, PeerStream,
    protocol::{self, PROTOCOL_VERSION, WORLD, read_json, write_json},
};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::{Read, Write},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use uuid::Uuid;
mod archive;
mod journal;
mod pacing;
use journal::Journal;
pub(crate) use journal::recover;
pub use pacing::{paced_progress, progress_lines, progress_text, remaining_text};

pub type Confirmation = Arc<dyn Fn(SteamId, &str, &str) -> bool + Send + Sync>;
pub type Progress = Arc<dyn Fn(&str, u64, u64) + Send + Sync>;
pub type BuildPath = Arc<dyn Fn(&str) -> String + Send + Sync>;

#[derive(Clone)]
pub struct TransferSession {
    pub minecraft: PathBuf,
    pub context: WorldContext,
    pub confirm: Confirmation,
    pub available: Arc<dyn Fn() -> bool + Send + Sync>,
    pub progress: Progress,
    pub installation_path: BuildPath,
    pub compatibility_path: BuildPath,
    pub hosted_world: Arc<dyn Fn() -> Option<PathBuf> + Send + Sync>,
    busy: Arc<AtomicBool>,
    cancelled: Arc<AtomicBool>,
    channel: Arc<Mutex<Option<PeerStream>>>,
    completed: Arc<Mutex<Option<(PathBuf, bool)>>>,
}
impl TransferSession {
    pub fn new(minecraft: PathBuf, context: WorldContext) -> Self {
        Self {
            minecraft,
            context,
            confirm: Arc::new(|_, _, _| false),
            available: Arc::new(|| true),
            progress: Arc::new(|_, _, _| {}),
            installation_path: Arc::new(str::to_owned),
            compatibility_path: Arc::new(str::to_owned),
            hosted_world: Arc::new(|| None),
            busy: Arc::default(),
            cancelled: Arc::default(),
            channel: Arc::default(),
            completed: Arc::default(),
        }
    }
    /// Relative to Minecraft/Worlds. True for a received world, false for a
    /// sent world. Probes and declined requests do not change the selection.
    pub fn completed_world(&self) -> Option<(PathBuf, bool)> {
        self.completed.lock().ok()?.clone()
    }
    fn finished(&self, world: &Path, received: bool) {
        if let Ok(relative) = world.strip_prefix(self.minecraft.join("Worlds"))
            && let Ok(mut completed) = self.completed.lock()
        {
            *completed = Some((relative.to_owned(), received));
        }
    }
    pub fn is_busy(&self) -> bool {
        self.busy.load(Ordering::Acquire)
    }
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        if let Ok(channel) = self.channel.lock()
            && let Some(c) = channel.as_ref()
        {
            c.cancel()
        }
    }
    fn begin(&self) -> io::Result<Operation<'_>> {
        if !(self.available)() || self.busy.swap(true, Ordering::AcqRel) {
            return Err(invalid(
                "Дождитесь закрытия игры или завершения другой передачи",
            ));
        }
        self.cancelled.store(false, Ordering::Release);
        if let Ok(mut completed) = self.completed.lock() {
            *completed = None;
        }
        Ok(Operation(self))
    }
    fn check(&self) -> io::Result<()> {
        if self.cancelled.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "Передача мира отменена",
            ));
        }
        Ok(())
    }
    fn attach(&self, stream: &PeerStream) -> io::Result<()> {
        *self
            .channel
            .lock()
            .map_err(|_| invalid("Ошибка канала передачи"))? = Some(stream.clone());
        self.check()
    }
}
struct Operation<'a>(&'a TransferSession);
impl Drop for Operation<'_> {
    fn drop(&mut self) {
        if let Ok(mut channel) = self.0.channel.lock() {
            channel.take();
        }
        (self.0.progress)("", 0, 0);
        self.0.busy.store(false, Ordering::Release);
    }
}
#[derive(Default, Serialize, Deserialize, Debug)]
#[serde(default, rename_all = "camelCase")]
struct Header {
    protocol: String,
    protocol_version: u32,
    message_type: String,
    transfer_id: String,
    sender_name: String,
    sender_identity_id: String,
    sender_steam_id64: String,
    sender_identity_name: String,
    owner_identity_id: String,
    owner_steam_id64: String,
    owner_identity_name: String,
    size: u64,
    world_sha256: String,
    player_manifest_sha256: String,
    waypoint_manifest_sha256: String,
    file_name: String,
    world_name: String,
}
impl Header {
    fn new(ctx: &WorldContext, kind: &str, id: &str, name: &str) -> Self {
        Self {
            protocol: WORLD.into(),
            protocol_version: PROTOCOL_VERSION,
            message_type: kind.into(),
            transfer_id: id.into(),
            sender_name: ctx.identity_name.clone(),
            sender_identity_id: ctx.minecraft_uuid(),
            sender_steam_id64: ctx.steam_id.to_string(),
            sender_identity_name: ctx.identity_name.clone(),
            file_name: if kind == "Probe" {
                "probe".into()
            } else {
                "world.zip".into()
            },
            world_name: name.into(),
            ..Default::default()
        }
    }
    fn authenticate(&self, peer: SteamId) -> io::Result<()> {
        if self.protocol != WORLD
            || !protocol::compatible(self.protocol_version)
            || self.sender_steam_id64 != peer.to_string()
            || (!self.sender_identity_id.is_empty()
                && !self
                    .sender_identity_id
                    .eq_ignore_ascii_case(&lm_steam::minecraft_uuid(peer)))
        {
            return Err(invalid(
                "Отправитель не совпадает с подключением Steam или использует неизвестную версию протокола",
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;

#[derive(Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Frame {
    protocol: String,
    protocol_version: u32,
    message_type: String,
    transfer_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    command: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    stage: String,
    current: u64,
    total: u64,
}
impl Frame {
    fn new(id: &str, kind: &str) -> Self {
        Self {
            protocol: WORLD.into(),
            protocol_version: PROTOCOL_VERSION,
            message_type: kind.into(),
            transfer_id: id.into(),
            ..Default::default()
        }
    }
    fn valid(&self, id: &str) -> bool {
        self.protocol == WORLD
            && protocol::compatible(self.protocol_version)
            && self.transfer_id == id
    }
}
fn next_frame<T: serde::de::DeserializeOwned>(
    stream: &mut impl Read,
    session: &TransferSession,
    id: &str,
) -> io::Result<T> {
    let mut last = (String::new(), 0);
    let mut changed = Instant::now();
    let mut posted = None;
    loop {
        session.check()?;
        let data = protocol::read_frame(stream)?;
        let f: Frame = serde_json::from_slice(&data)?;
        if !f.valid(id) {
            return Err(invalid("Неверный идентификатор передачи"));
        }
        if f.message_type != "Progress" {
            return Ok(serde_json::from_slice(&data)?);
        }
        let stage_changed = last.0 != f.stage;
        if stage_changed || last.1 != f.current {
            changed = Instant::now();
            last = (f.stage.clone(), f.current)
        }
        if changed.elapsed() > Duration::from_secs(1800) {
            return Err(io::ErrorKind::TimedOut.into());
        }
        if stage_changed
            || posted.is_none_or(|time: Instant| time.elapsed() >= Duration::from_millis(50))
        {
            let label = match f.stage.as_str() {
                "Snapshot" => "Копирование у отправителя",
                "Profiles" => "Профили у отправителя",
                "Compress" => "Сжатие у отправителя",
                "Extract" => "Распаковка у получателя",
                "Verify" => "Проверка у получателя",
                "Install" => "Установка у получателя",
                "Escrow" => "Завершение у отправителя",
                _ => "Передача мира",
            };
            (session.progress)(label, f.current, f.total);
            posted = Some(Instant::now());
        }
    }
}
/// The worker can spend several seconds on one filesystem call. Send periodic
/// frames from the connection thread even when no byte count has changed.
fn stage<T: Send>(
    stream: &mut impl Write,
    s: &TransferSession,
    id: &str,
    stage: &str,
    label: &str,
    run: impl FnOnce(&mut dyn FnMut(u64, u64) -> io::Result<()>) -> io::Result<T> + Send,
) -> io::Result<T> {
    use std::sync::mpsc::{RecvTimeoutError, sync_channel};
    let mut frame = Frame::new(id, "Progress");
    frame.stage = stage.into();
    s.check()?;
    write_json(stream, &frame)?;
    (s.progress)(label, 0, 0);
    std::thread::scope(|scope| {
        let (tx, rx) = sync_channel(1);
        let worker = scope.spawn(move || {
            let mut prior = Instant::now();
            run(&mut |current, total| {
                s.check()?;
                if prior.elapsed() >= Duration::from_millis(50) || (current == total && total > 0) {
                    if let Err(std::sync::mpsc::TrySendError::Disconnected(_)) =
                        tx.try_send((current, total))
                    {
                        return Err(io::ErrorKind::BrokenPipe.into());
                    }
                    prior = Instant::now()
                }
                Ok(())
            })
        });
        let mut sent = Instant::now();
        loop {
            s.check()?;
            match rx.recv_timeout(Duration::from_secs(5)) {
                Ok((current, total)) => {
                    frame.current = current;
                    frame.total = total;
                    (s.progress)(label, current, total);
                    if sent.elapsed() < Duration::from_millis(250) && current < total {
                        continue;
                    }
                }
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {}
            }
            write_json(stream, &frame)?;
            sent = Instant::now();
        }
        worker
            .join()
            .map_err(|_| invalid("Ошибка обработки данных мира"))?
    })
}
fn probe(network: &PeerNetwork, peer: SteamId, s: &TransferSession) -> io::Result<()> {
    let header = Header::new(&s.context, "Probe", "", "");
    let timeout = Duration::from_secs(15);
    let mut attempts = 0;
    loop {
        s.check()?;
        attempts += 1;
        let outcome = (|| {
            let mut p = network.connect_timeout(peer, timeout)?;
            s.attach(&p)?;
            p.set_read_timeout(timeout);
            p.set_write_timeout(timeout);
            write_json(&mut p, &header)?;
            let ack: Ack = read_json(&mut p)?;
            ack.validate(&header, "Probe")
        })();
        if outcome.is_ok() || attempts == 3 {
            return outcome;
        }
        for _ in 0..30 {
            s.check()?;
            std::thread::sleep(Duration::from_millis(100))
        }
    }
}
pub fn send(
    network: &PeerNetwork,
    peer: SteamId,
    world: &Path,
    s: &TransferSession,
) -> io::Result<()> {
    let _op = s.begin()?;
    (s.progress)("Проверка получателя", 0, 0);
    probe(network, peer, s)?;
    (s.progress)("Сохранение точек", 0, 0);
    {
        guard(&for_build(&s.minecraft, "")?, world)?;
        let _lease = lock_closed(world)?;
        waypoints::flush_before_transfer(s, world)?;
    }
    (s.progress)("Подключение к получателю", 0, 0);
    let mut stream = network.connect_file(peer)?;
    s.attach(&stream)?;
    stream.set_write_timeout(Duration::from_secs(240));
    send_connected(&mut stream, world, s)
}
fn send_connected(
    stream: &mut impl lm_steam::file::FileIo,
    world: &Path,
    s: &TransferSession,
) -> io::Result<()> {
    let root = &s.minecraft;
    guard(&for_build(root, "")?, world)?;
    if !saves::world(world)? || !saves::enumerate(root)?.iter().any(|p| p == world) {
        return Err(invalid("Выберите существующий мир"));
    }
    let lock = lock_closed(world)?;
    let _lease = journal::acquire(root)?;
    let id = Uuid::new_v4().simple().to_string();
    let (mut j, dir) = Journal::start(root, &id, Some(world))?;
    let result = (|| {
        let name = filename(world)?;
        let mut h = Header::new(&s.context, "Prepare", &id, name);
        write_json(stream, &h)?;
        (s.progress)("Ожидание ответа получателя", 0, 0);
        let prepared: Ack = read_json(stream)?;
        prepared.validate(&h, "Preparing")?;
        let working = dir.join("staging-world");
        let zip = dir.join("world.zip");
        let original = stage(
            stream,
            s,
            &id,
            "Snapshot",
            "Копирование мира",
            |tick| archive::snapshot(world, &working, tick),
        )?;
        let (meta, players, points) = stage(
            stream,
            s,
            &id,
            "Profiles",
            "Подготовка профилей",
            |_| {
                let mut m = read_metadata(&working)?.unwrap_or_default();
                m.bind(&s.context, false);
                profiles::record_pack_platform(root, world, &mut m)?;
                if !m.build_relative_path.is_empty() {
                    let build = (s.compatibility_path)(&m.build_relative_path);
                    if !valid_leaf(&build) {
                        return Err(invalid("Имя сборки непригодно для передачи"));
                    }
                    m.build_relative_path = build;
                }
                json(&working.join(METADATA), &m)?;
                profiles::prepare_transfer(root, &working, &s.context, true)?;
                Ok((
                    m,
                    hash(&working.join(PLAYERS))?,
                    waypoints::manifest_hash(&working, true)?,
                ))
            },
        )?;
        h.owner_identity_id = meta.owner_identity_id;
        h.owner_identity_name = meta.owner_identity_name;
        h.owner_steam_id64 = meta.owner_steam_id64;
        h.player_manifest_sha256 = players;
        h.waypoint_manifest_sha256 = points;
        h.world_sha256 = stage(stream, s, &id, "Compress", "Сжатие мира", |tick| {
            archive::hash_tree(&working, Some(&zip), tick)
        })?;
        h.size = fs::metadata(&zip)?.len();
        h.message_type = "Transfer".into();
        write_json(stream, &h)?;
        send_bulk(
            &mut File::open(&zip)?,
            &mut lm_steam::file::Body::new(stream, true, h.size)?,
            h.size,
            s,
        )?;
        stream.flush()?;
        let ready: Ack = next_frame(stream, s, &id)?;
        ready.validate(&h, "Ready")?;
        stage(
            stream,
            s,
            &id,
            "Escrow",
            "Перенос исходного мира",
            |tick| {
                s.check()?;
                if !(s.available)() {
                    return Err(invalid("Закройте Minecraft перед передачей мира"));
                }
                original.ensure_current(world, tick)?;
                let dest = checked_join(&dir, "escrow")?;
                fs::create_dir(&dest)?;
                guard(root, world)?;
                // Win32 disallows moving a directory across parents while any file
                // inside is open. Release the range lock immediately at the rename.
                if lock.is_none() {
                    drop(lock_closed(world)?)
                }
                drop(lock);
                rename_new(world, &j.escrow_path)
            },
        )?;
        j.state(&dir, "Escrowed")?;
        s.check()?;
        j.state(&dir, "CommitSent")?;
        let mut control = Frame::new(&id, "Control");
        control.command = "Commit".into();
        write_json(stream, &control)?;
        let committed: Ack = next_frame(stream, s, &id)?;
        committed.validate(&h, "Committed")?;
        j.state(&dir, "Committed")?;
        s.finished(world, false);
        Ok(())
    })();
    j.settle(root, &dir)?;
    if j.state == "CommitSent" {
        return Err(invalid(format!(
            "Приём мира не подтверждён. Копия сохранена в {}",
            j.escrow_path.display()
        )));
    }
    result
}
fn send_bulk(
    input: &mut impl Read,
    output: &mut impl Write,
    size: u64,
    s: &TransferSession,
) -> io::Result<()> {
    use std::sync::{atomic::AtomicU64, mpsc};
    let queued = s
        .channel
        .lock()
        .map_err(|_| invalid("Ошибка канала передачи"))?
        .clone();
    let Some(channel) = queued else {
        return copy_bulk(input, output, size, s, "Отправка мира");
    };
    let submitted = AtomicU64::new(0);
    (s.progress)("Отправка мира", 0, size);
    std::thread::scope(|scope| {
        let (tx, rx) = mpsc::channel::<()>();
        let sent = &submitted;
        let watch = scope.spawn(move || {
            let mut previous = 0;
            let mut changed = Instant::now();
            while matches!(
                rx.recv_timeout(Duration::from_millis(250)),
                Err(mpsc::RecvTimeoutError::Timeout)
            ) {
                let delivered = sent
                    .load(Ordering::Acquire)
                    .saturating_sub(channel.queued_bytes() as u64);
                if delivered > previous {
                    previous = delivered;
                    changed = Instant::now()
                }
                (s.progress)("Отправка мира", previous, size);
                if changed.elapsed() > Duration::from_secs(240) {
                    channel.cancel();
                    return Err(invalid("Steam перестал передавать данные игроку"));
                }
            }
            Ok(())
        });
        let result = (|| {
            let mut buf = vec![0u8; 1024 * 1024];
            let mut left = size;
            while left > 0 {
                s.check()?;
                let n = (left as usize).min(buf.len());
                input.read_exact(&mut buf[..n])?;
                let mut chunk = &buf[..n];
                while !chunk.is_empty() {
                    let written = output.write(chunk)?;
                    if written == 0 {
                        return Err(io::ErrorKind::WriteZero.into());
                    }
                    submitted.fetch_add(written as u64, Ordering::Release);
                    chunk = &chunk[written..];
                }
                left -= n as u64;
            }
            output.flush()
        })();
        drop(tx);
        watch
            .join()
            .map_err(|_| invalid("Ошибка контроля передачи мира"))??;
        result?;
        (s.progress)("Отправка мира", size, size);
        Ok(())
    })
}
fn copy_bulk(
    input: &mut impl Read,
    output: &mut impl Write,
    size: u64,
    s: &TransferSession,
    label: &str,
) -> io::Result<()> {
    let mut buf = vec![0u8; 1024 * 1024];
    let mut done = 0;
    let mut time = Instant::now();
    (s.progress)(label, 0, size);
    while done < size {
        s.check()?;
        let amount = ((size - done) as usize).min(buf.len());
        let n = input.read(&mut buf[..amount])?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        output.write_all(&buf[..n])?;
        done += n as u64;
        if time.elapsed() >= Duration::from_millis(50) || done == size {
            (s.progress)(label, done, size);
            time = Instant::now()
        }
    }
    Ok(())
}

pub fn receive(
    stream: &mut PeerStream,
    peer: SteamId,
    persona: &str,
    first: &[u8],
    s: &TransferSession,
) -> io::Result<()> {
    let h: Header = serde_json::from_slice(first)?;
    let id = h.transfer_id.clone();
    let result = receive_connected(
        stream,
        peer,
        persona,
        h,
        s,
        |p| s.attach(p),
        |p, bulk| p.set_read_timeout(Duration::from_secs(if bulk { 360 } else { 90 })),
    );
    if let Err(error) = &result {
        stream.set_write_timeout(Duration::from_secs(5));
        let header = Header {
            transfer_id: id,
            ..Default::default()
        };
        let _ = write_json(
            stream,
            &Ack::make(&header, "Rejected", false, &error.to_string()),
        );
    }
    result
}
fn receive_connected<S: lm_steam::file::FileIo>(
    stream: &mut S,
    peer: SteamId,
    persona: &str,
    mut h: Header,
    s: &TransferSession,
    attach: impl FnOnce(&mut S) -> io::Result<()>,
    timeout: impl Fn(&mut S, bool),
) -> io::Result<()> {
    h.authenticate(peer)?;
    if h.message_type == "Probe" {
        let available = !s.is_busy() && (s.available)();
        return write_json(
            stream,
            &Ack::make(
                &h,
                "Probe",
                available,
                if available {
                    "ready"
                } else {
                    "Minecraft или передача уже запущены"
                },
            ),
        );
    }
    let id = h.transfer_id.clone();
    if !journal::valid_id(&id) || !matches!(h.message_type.as_str(), "Transfer" | "Prepare") {
        return Err(invalid("Некорректный запрос передачи"));
    }
    let _op = s.begin()?;
    attach(stream)?;
    (s.progress)("Ожидание подтверждения", 0, 0);
    if !(s.confirm)(peer, persona, &h.world_name) {
        return write_json(
            stream,
            &Ack::make(&h, "Rejected", false, "Получатель отклонил приём мира."),
        );
    }
    s.check()?;
    let root = &s.minecraft;
    let _lease = journal::acquire(root)?;
    let (mut j, dir) = Journal::start(root, &id, None)?;
    let result = (|| {
        if h.message_type == "Prepare" {
            write_json(stream, &Ack::make(&h, "Preparing", true, "watching"))?;
            let next: Header = next_frame(stream, s, &id)?;
            next.authenticate(peer)?;
            if next.message_type != "Transfer" || next.world_name != h.world_name {
                return Err(invalid("Мир изменился после подтверждения"));
            }
            h = next;
        }
        if h.size == 0
            || [
                &h.world_sha256,
                &h.player_manifest_sha256,
                &h.waypoint_manifest_sha256,
            ]
            .iter()
            .any(|v| v.len() != 64 || !v.bytes().all(|c| c.is_ascii_hexdigit()))
        {
            return Err(invalid("Отсутствуют размеры или контрольные суммы мира"));
        }
        archive::enough_space(&dir, h.size, 0)?;
        let zip = dir.join("world.zip");
        let staged = dir.join("staging-world");
        let mut f = File::create_new(&zip)?;
        timeout(stream, true);
        copy_bulk(
            &mut lm_steam::file::Body::new(stream, false, h.size)?,
            &mut f,
            h.size,
            s,
            "Получение мира",
        )?;
        timeout(stream, false);
        f.sync_all()?;
        drop(f);
        stage(
            stream,
            s,
            &id,
            "Extract",
            "Распаковка мира",
            |tick| archive::extract(&zip, &staged, tick),
        )?;
        let digest = stage(
            stream,
            s,
            &id,
            "Verify",
            "Проверка мира",
            |tick| archive::hash_tree(&staged, None, tick),
        )?;
        if !h.world_sha256.eq_ignore_ascii_case(&digest) {
            return Err(invalid("Контрольная сумма мира не совпадает"));
        }
        let (installed, build) = stage(
            stream,
            s,
            &id,
            "Install",
            "Подготовка профилей",
            |_| {
                validate_manifest(&staged)?;
                if !hash(&staged.join(PLAYERS))?.eq_ignore_ascii_case(&h.player_manifest_sha256)
                    || !waypoints::manifest_hash(&staged, false)?
                        .eq_ignore_ascii_case(&h.waypoint_manifest_sha256)
                {
                    return Err(invalid("Контрольные суммы профилей и точек не совпадают"));
                }
                profiles::prepare_transfer(root, &staged, &s.context, false)?;
                let mut m = read_metadata(&staged)?
                    .ok_or_else(|| invalid("Нет данных о владельце мира"))?;
                if m.owner_identity_id.trim().is_empty() {
                    m.owner_identity_id = h.owner_identity_id.clone();
                    m.owner_identity_name = h.owner_identity_name.clone();
                    m.owner_steam_id64 = h.owner_steam_id64.clone();
                }
                m.bind(&s.context, true);
                if !m.build_relative_path.is_empty() {
                    let build = (s.installation_path)(&m.build_relative_path);
                    if !valid_leaf(&build) {
                        return Err(invalid("Невозможно определить сборку"));
                    }
                    m.build_relative_path = build;
                }
                json(&staged.join(METADATA), &m)?;
                Ok((hash(&staged.join(PLAYERS))?, m.build_relative_path))
            },
        )?;
        if !(s.available)() {
            return Err(invalid("Закройте Minecraft перед приёмом мира"));
        }
        j.state(&dir, "Ready")?;
        write_json(stream, &Ack::make(&h, "Ready", true, "ready"))?;
        let control: Frame = next_frame(stream, s, &id)?;
        if control.message_type != "Control" || control.command != "Commit" {
            return Err(invalid("Получена неверная команда установки"));
        }
        let destination = stage(
            stream,
            s,
            &id,
            "Install",
            "Установка мира",
            |_| {
                s.check()?;
                if !(s.available)() {
                    return Err(invalid("Закройте Minecraft перед приёмом мира"));
                }
                j.install(root, &dir, &h.world_name, &build)
            },
        )?;
        let mut ack = Ack::make(&h, "Committed", true, "accepted");
        ack.player_manifest_sha256 = installed;
        write_json(stream, &ack)?;
        j.state(&dir, "Committed")?;
        s.finished(&destination, true);
        Ok(())
    })();
    if !matches!(j.state.as_str(), "Installed" | "CommitReceived") {
        j.settle(root, &dir)?
    }
    result
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Ack {
    protocol: String,
    protocol_version: u32,
    ok: bool,
    stage: String,
    transfer_id: String,
    message: String,
    world_sha256: String,
    player_manifest_sha256: String,
    waypoint_manifest_sha256: String,
}
impl Ack {
    fn make(h: &Header, stage: &str, ok: bool, msg: &str) -> Self {
        Self {
            protocol: WORLD.into(),
            protocol_version: PROTOCOL_VERSION,
            stage: stage.into(),
            ok,
            transfer_id: h.transfer_id.clone(),
            message: msg.into(),
            world_sha256: h.world_sha256.clone(),
            player_manifest_sha256: h.player_manifest_sha256.clone(),
            waypoint_manifest_sha256: h.waypoint_manifest_sha256.clone(),
        }
    }
    fn validate(&self, h: &Header, stage: &str) -> io::Result<()> {
        if self.protocol != WORLD
            || !protocol::compatible(self.protocol_version)
            || self.transfer_id != h.transfer_id
            || !self.ok
            || self.stage != stage
        {
            return Err(invalid(format!(
                "Нет подтверждения {stage}: {}",
                self.message
            )));
        }
        if matches!(stage, "Ready" | "Committed")
            && (!self.world_sha256.eq_ignore_ascii_case(&h.world_sha256)
                || !self
                    .waypoint_manifest_sha256
                    .eq_ignore_ascii_case(&h.waypoint_manifest_sha256)
                || self.player_manifest_sha256.trim().is_empty()
                || (stage == "Ready"
                    && !self
                        .player_manifest_sha256
                        .eq_ignore_ascii_case(&h.player_manifest_sha256)))
        {
            return Err(invalid("Получатель подтвердил другие данные мира"));
        }
        Ok(())
    }
}
