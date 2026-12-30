//! Minecraft Java installation, profile resolution and process lifetime.
mod arguments;
mod catalog;
mod game;
mod hierarchy;
mod identity;
mod java;
mod loaders;
mod mappings;
mod placement;
mod process;
mod receipts;
mod remap;
mod removal;
mod store;
mod termination;

use anyhow::{Context, Result, ensure};
pub use catalog::{cached_steam_catalog, supports_steam};
use lm_io::{Http, safe_join};
pub use process::{GameExit, GameSession, RunningGame, live_sessions};
pub use removal::JavaRemoval;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use store::{file_lock, json_file, segment, sha256, text};
pub use termination::MemoryIssue;

/// One accepted pack preparation. Tokens are deliberately excluded from Debug.
pub struct LaunchRequest {
    pub minecraft: PathBuf,
    pub pack: PathBuf,
    pub instance: PathBuf,
    pub nickname: String,
    pub uuid: String,
    pub steam_id: u64,
    pub heap_gb: u32,
    pub access_token: String,
    pub window_size: Option<(u32, u32)>,
    pub offline: bool,
    pub extra_jvm: Vec<String>,
    pub environment: BTreeMap<String, String>,
    pub http: Option<Http>,
    pub cancel: Arc<AtomicBool>,
    pub release: u32,
}

impl LaunchRequest {
    pub fn new(
        minecraft: impl Into<PathBuf>,
        pack: impl Into<PathBuf>,
        instance: impl Into<PathBuf>,
        nickname: impl Into<String>,
        uuid: impl Into<String>,
        steam_id: u64,
        heap_gb: u32,
    ) -> Self {
        Self {
            minecraft: minecraft.into(),
            pack: pack.into(),
            instance: instance.into(),
            nickname: nickname.into(),
            uuid: uuid.into(),
            steam_id,
            heap_gb,
            access_token: String::new(),
            window_size: None,
            offline: false,
            extra_jvm: Vec::new(),
            environment: BTreeMap::new(),
            http: None,
            cancel: Arc::default(),
            release: source_release(),
        }
    }
    fn name(&self) -> Result<&str> {
        self.pack
            .file_name()
            .and_then(|s| s.to_str())
            .context("Не задано имя сборки")
    }
    fn check(&self) -> Result<()> {
        ensure!(!self.cancel.load(Ordering::Acquire), "Подготовка отменена");
        Ok(())
    }
}
fn source_release() -> u32 {
    env!("LAUNCHER_RELEASE").parse().expect("release number")
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProgressUnit {
    Steps,
    Bytes,
}

#[derive(Clone, Debug)]
pub struct Progress {
    pub label: String,
    pub done: u64,
    pub total: u64,
    pub unit: ProgressUnit,
}

/// Number two distinct stages only when the first one actually runs.
/// Keep the technical loader IDs unchanged in catalogs and JVM arguments.
fn stage_labels(subject: &str, repeated: bool) -> [String; 2] {
    let label = match subject {
        "LegacyFabric" => "Legacy Fabric",
        "Vanilla" => "Minecraft",
        other => other,
    };
    if repeated {
        [format!("{label} 1/2"), format!("{label} 2/2")]
    } else {
        [label.into(), label.into()]
    }
}

#[test]
fn download_progress_numbers_only_repeated_subjects() {
    assert_eq!(stage_labels("Java", true), ["Java 1/2", "Java 2/2"]);
    assert_eq!(stage_labels("Java", false), ["Java", "Java"]);
    assert_eq!(stage_labels("Vanilla", false), ["Minecraft", "Minecraft"]);
    assert_eq!(
        stage_labels("LegacyFabric", true),
        ["Legacy Fabric 1/2", "Legacy Fabric 2/2"]
    );
    assert_eq!(stage_labels("NeoForge", false), ["NeoForge", "NeoForge"]);
}

type Listener<'a> = dyn Fn(Progress) + Send + Sync + 'a;

struct Preparation<'a> {
    request: &'a LaunchRequest,
    http: Http,
    progress: &'a Listener<'a>,
    desc: Descriptor,
    launcher: PathBuf,
    shared: PathBuf,
    runtime: PathBuf,
}

impl Preparation<'_> {
    fn report(&self, label: &str, done: u64, total: u64) {
        (self.progress)(Progress {
            label: label.to_owned(),
            done,
            total,
            unit: ProgressUnit::Steps,
        })
    }
    fn report_bytes(&self, label: &str, done: u64, total: u64) {
        (self.progress)(Progress {
            label: label.to_owned(),
            done,
            total,
            unit: ProgressUnit::Bytes,
        })
    }
    async fn get(&self, url: &str, limit: u64) -> Result<Vec<u8>> {
        self.request.check()?;
        ensure!(
            !self.request.offline,
            "Для загрузки файлов требуется подключение к интернету"
        );
        self.http.get(url, limit, &self.request.cancel).await
    }
}

#[derive(Clone, Debug)]
struct Descriptor {
    game: String,
    loader: String,
    version: String,
    client: String,
    java: Option<u32>,
    sharing: bool,
    hash: String,
}
impl Descriptor {
    fn read(pack: &Path) -> Result<Self> {
        Self::parse(&json_file(
            &safe_join(pack, Path::new("portable-pack.json"))?,
            4 << 20,
        )?)
    }
    fn parse(doc: &Value) -> Result<Self> {
        ensure!(
            doc["schemaVersion"] == 1,
            "Неизвестный формат portable-pack.json"
        );
        let game = segment(text(doc, "minecraftVersion")?)?.to_owned();
        let loader = text(&doc["loader"], "type")?.to_ascii_lowercase();
        ensure!(
            matches!(
                loader.as_str(),
                "vanilla" | "forge" | "neoforge" | "fabric" | "legacyfabric" | "quilt"
            ),
            "Неизвестный загрузчик Minecraft"
        );
        let version = if loader == "vanilla" {
            String::new()
        } else {
            segment(text(&doc["loader"], "version")?)?.to_owned()
        };
        let client = doc["clientJar"]
            .as_str()
            .unwrap_or_default()
            .trim()
            .to_owned();
        if !client.is_empty() {
            segment(&client)?;
            ensure!(
                client.to_ascii_lowercase().ends_with(".jar"),
                "Неверное имя клиентского JAR"
            );
        }
        let java = if doc["javaMajorVersion"].is_null() {
            None
        } else {
            Some(u32::try_from(
                doc["javaMajorVersion"]
                    .as_u64()
                    .context("Неверная версия Java")?,
            )?)
        };
        ensure!(
            doc["preserveWorldSettingsOnShare"].is_null()
                || doc["preserveWorldSettingsOnShare"].is_boolean(),
            "Неверный параметр сохранения настроек мира"
        );
        let sharing = doc["preserveWorldSettingsOnShare"] == true;
        let mut canonical = format!("1\n{game}\n{loader}\n{version}\n{client}");
        if let Some(major) = java {
            canonical.push_str(&format!("\njavaMajorVersion={major}"));
        }
        if sharing {
            canonical.push_str("\npreserveWorldSettingsOnShare=true");
        }
        Ok(Self {
            game,
            loader,
            version,
            client,
            java,
            sharing,
            hash: sha256(canonical.as_bytes()),
        })
    }
    fn loader_name(&self) -> &'static str {
        match self.loader.as_str() {
            "forge" => "Forge",
            "neoforge" => "NeoForge",
            "fabric" => "Fabric",
            "legacyfabric" => "LegacyFabric",
            "quilt" => "Quilt",
            _ => "Vanilla",
        }
    }
    fn profile_id(&self) -> String {
        let game = &self.game;
        let v = &self.version;
        match self.loader.as_str() {
            "forge" => format!(
                "{game}-forge-{}",
                v.strip_prefix(&format!("{game}-")).unwrap_or(v)
            ),
            "neoforge" => format!("neoforge-{v}"),
            "vanilla" => game.clone(),
            other => format!("{other}-loader-{v}-{game}"),
        }
    }
}

/// Read-only descriptor fields for diagnostic snapshots, using the launcher's canonical hash.
pub fn descriptor_summary(pack: &Path) -> Result<(String, String)> {
    let descriptor = Descriptor::read(pack)?;
    Ok((descriptor.game, descriptor.hash))
}

/// Prepare a launch without starting the client. The caller can inspect the
/// selected profile and Java version without receiving user credentials.
pub struct PreparedGame {
    pub profile_id: String,
    pub java_major: u32,
    pub javaw: PathBuf,
    main: String,
    command: std::process::Command,
    request: LaunchRequest,
    components: catalog::Components,
    _guard: fs::File,
    argument_file: Option<store::OwnedPath>,
    notice_dir: Option<store::OwnedPath>,
}

pub async fn prepare(
    mut request: LaunchRequest,
    progress: impl Fn(Progress) + Send + Sync,
) -> Result<PreparedGame> {
    request.check()?;
    let root = &request.minecraft;
    if request.window_size.is_none() {
        request.window_size = placement::startup(root);
    }
    ensure!(
        root.is_absolute() && root.is_dir(),
        "Не найдена папка Minecraft"
    );
    ensure!(
        (1..=128).contains(&request.heap_gb),
        "Недопустимый размер памяти"
    );
    ensure!(
        safe_join(root, Path::new("Packs").join(request.name()?).as_path())? == request.pack,
        "Сборка вне Minecraft/Packs"
    );
    let instance = request
        .instance
        .strip_prefix(root)
        .context("Экземпляр вне Minecraft")?;
    ensure!(
        instance.starts_with("Personal") && request.instance.is_dir(),
        "Не найден игровой экземпляр"
    );
    safe_join(root, instance)?;
    let launcher = safe_join(root, Path::new("Launcher"))?;
    let shared = safe_join(&launcher, Path::new("Shared"))?;
    let legacy = safe_join(&launcher, Path::new("Runtimes"))?;
    let layout = safe_join(&launcher, Path::new(".storage-layout.json"))?;
    let use_legacy =
        legacy.is_dir() && !json_file(&layout, 4096).is_ok_and(|v| v["schemaVersion"] == 1);
    let runtime = safe_join(
        &launcher,
        &Path::new(if use_legacy {
            "Runtimes"
        } else {
            "PackRuntimes"
        })
        .join(request.name()?),
    )?;
    fs::create_dir_all(&runtime)?;
    let guard = file_lock(&launcher.join(".shared-runtime.lock"))?;
    ensure!(
        live_sessions(root)?.is_empty(),
        "Закройте уже запущенную игру"
    );
    let ctx = Preparation {
        request: &request,
        http: match request.http.clone() {
            Some(h) => h,
            None => Http::new()?,
        },
        progress: &progress,
        desc: Descriptor::read(&request.pack)?,
        launcher,
        shared,
        runtime,
    };
    ctx.report("Проверка", 0, 0);
    let components = catalog::prepare(&ctx).await.context("Компоненты игры")?;
    let java = java::ensure(&ctx, &components)
        .await
        .context("Установка Java")?;
    let profile = game::prepare(&ctx, &components, &java)
        .await
        .context("Подготовка файлов Minecraft")?;
    ctx.request.check()?;
    let hooks = identity::prepare(&ctx, &components, &profile, &java)
        .await
        .context("Подготовка адаптеров Minecraft")?;
    let (command, argument_file) = arguments::command(&ctx, &components, &profile, &java, &hooks)
        .context("Команда запуска игры")?;
    ensure!(
        Descriptor::read(&request.pack)?.hash == ctx.desc.hash,
        "Файлы сборки изменились. Повторите запуск."
    );
    ctx.report("Готовится к запуску", 1, 1);
    request.check()?;
    Ok(PreparedGame {
        main: profile.main()?.to_owned(),
        profile_id: profile.id,
        java_major: components.major,
        javaw: java.join("bin/javaw.exe"),
        command,
        request,
        components,
        _guard: guard,
        argument_file,
        notice_dir: hooks.notice_dir,
    })
}

pub async fn launch(
    request: LaunchRequest,
    progress: impl Fn(Progress) + Send + Sync,
) -> Result<RunningGame> {
    prepare(request, progress).await?.start().await
}

#[cfg(test)]
fn reference() -> Value {
    serde_json::from_str(include_str!("../tests/fixtures/558.json")).unwrap()
}

#[test]
fn matches_558_descriptor_and_profile_identity() {
    for row in reference()["receipts"].as_array().unwrap() {
        let d = Descriptor::parse(&row["descriptor"]).unwrap();
        assert_eq!(row["descriptorHash"], d.hash);
        assert_eq!(row["profileId"], d.profile_id());
    }
}
