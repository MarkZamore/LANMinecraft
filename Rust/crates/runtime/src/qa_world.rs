//! Synthetic, version-specific worlds for the ignored QuickPlay tests.
//! Only metadata is seeded. The client creates every actual player and chunk.
use super::*;
use flate2::{Compression, read::GzDecoder, write::GzEncoder};

const NAME: &str = "QuickPlay-QA";

pub(super) fn enabled() -> bool {
    std::env::var("LM_RUNTIME_WORLD").as_deref() == Ok("1")
}

#[derive(Default)]
struct Nbt(Vec<u8>);
impl Nbt {
    fn name(&mut self, name: &str) {
        assert!(name.is_ascii() && name.len() <= u16::MAX as usize);
        self.0.extend((name.len() as u16).to_be_bytes());
        self.0.extend(name.as_bytes());
    }
    fn tag(&mut self, kind: u8, key: &str, bytes: &[u8]) {
        self.0.push(kind);
        self.name(key);
        self.0.extend(bytes);
    }
    fn text(&mut self, key: &str, value: &str) {
        self.tag(8, key, &[]);
        self.name(value);
    }
    fn compound(&mut self, key: &str, body: impl FnOnce(&mut Self)) {
        self.tag(10, key, &[]);
        body(self);
        self.0.push(0);
    }
    fn write(path: &Path, body: impl FnOnce(&mut Self)) -> Result<()> {
        let mut nbt = Self::default();
        nbt.compound("", body);
        fs::create_dir_all(path.parent().unwrap())?;
        let mut writer = GzEncoder::new(File::create_new(path)?, Compression::fast());
        writer.write_all(&nbt.0)?;
        writer.finish()?;
        Ok(())
    }
}

fn seed(dir: &Path, version: &str) -> Result<()> {
    let data_version: i32 = match version {
        "1.20.1" => 3465,
        "1.21.1" => 3955,
        "26.3" => 5023,
        _ => bail!("Unexpected QuickPlay client"),
    };
    Nbt::write(&dir.join("level.dat"), |root| {
        root.compound("Data", |d| {
            d.text("LevelName", NAME);
            d.tag(3, "DataVersion", &data_version.to_be_bytes());
            d.tag(3, "version", &19133i32.to_be_bytes());
            d.tag(3, "GameType", &1i32.to_be_bytes());
            d.tag(4, "Time", &0i64.to_be_bytes());
            d.compound("Version", |v| {
                v.text("Name", version);
                v.text("Series", "main");
                v.tag(3, "Id", &data_version.to_be_bytes());
                v.tag(1, "Snapshot", &[0]);
            });
            d.compound("DataPacks", |p| {
                p.tag(9, "Enabled", &[8, 0, 0, 0, 1]);
                p.name("vanilla");
                p.tag(9, "Disabled", &[8, 0, 0, 0, 0]);
            });
            if version != "26.3" {
                d.compound("WorldGenSettings", generator);
            }
        });
    })?;
    if version == "26.3" {
        Nbt::write(&dir.join("data/minecraft/world_gen_settings.dat"), |root| {
            root.tag(3, "DataVersion", &data_version.to_be_bytes());
            root.compound("data", generator);
        })?;
    }
    Ok(())
}

fn generator(d: &mut Nbt) {
    d.tag(4, "seed", &558i64.to_be_bytes());
    d.tag(1, "generate_structures", &[1]);
    d.tag(1, "bonus_chest", &[0]);
    d.compound("dimensions", |dims| {
        for (name, preset) in [
            ("minecraft:overworld", "minecraft:overworld"),
            ("minecraft:the_nether", "minecraft:nether"),
            ("minecraft:the_end", "minecraft:end"),
        ] {
            dims.compound(name, |dim| {
                dim.text("type", name);
                dim.compound("generator", |generator| {
                    generator.text("type", "minecraft:noise");
                    generator.text("settings", preset);
                    generator.compound("biome_source", |source| {
                        if name == "minecraft:the_end" {
                            source.text("type", name);
                        } else {
                            source.text("type", "minecraft:multi_noise");
                            source.text("preset", preset);
                        }
                    });
                });
            });
        }
    });
}

#[derive(Debug, PartialEq)]
pub(super) struct Level {
    pub(super) sha256: String,
    pub(super) ticks: i64,
}
impl Level {
    pub(super) fn read(dir: &Path, name: &str) -> Result<Self> {
        let bytes = read(&safe_join(dir, Path::new("level.dat"))?, 16 << 20)?;
        let mut raw = Vec::new();
        GzDecoder::new(bytes.as_slice())
            .take(32 << 20)
            .read_to_end(&mut raw)?;
        ensure!(raw.windows(name.len()).any(|s| s == name.as_bytes()));
        let title = b"\x04\x00\x04Time";
        let offset = raw
            .windows(title.len())
            .position(|s| s == title)
            .context("Missing game time")?
            + title.len();
        let ticks = i64::from_be_bytes(
            raw.get(offset..offset + 8)
                .context("Missing ticks")?
                .try_into()?,
        );
        Ok(Self {
            sha256: sha256(&bytes),
            ticks,
        })
    }
    pub(super) fn report(&self, mode: &str, pass: u8, name: &str, started: Instant) {
        let summary = serde_json::json!({
            "mode":mode,"pass":pass,"world":name,"sha256":self.sha256,
            "ticks":self.ticks,"durationMs":started.elapsed().as_millis()
        });
        eprintln!("WORLD_QA {summary}");
    }
}

pub(super) fn has_chunks(dir: &Path) -> Result<bool> {
    for item in fs::read_dir(dir)? {
        let path = safe_join(dir, Path::new(&item?.file_name()))?;
        if path.is_dir() {
            if has_chunks(&path)? {
                return Ok(true);
            }
        } else if path.extension().is_some_and(|e| e == "mca") && path.metadata()?.len() > 8192 {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) async fn play(
    mc: &Path,
    instance: &Path,
    mut prepared: PreparedGame,
    request: impl Fn() -> Result<LaunchRequest>,
) -> Result<()> {
    let saves = if qa_modpack::enabled() {
        let expected = safe_join(mc, &Path::new("Worlds").join(instance.file_name().unwrap()))?;
        ensure!(fs::canonicalize(&expected)? == fs::canonicalize(instance.join("saves"))?);
        expected
    } else {
        safe_join(instance, Path::new("saves"))?
    };
    let world = OwnedPath::directory(&saves, NAME)?;
    let dir = &world.0;
    let (client, _) = crate::descriptor_summary(&prepared.request.pack)?;
    seed(dir, &client)?;
    let mut prior = Level::read(dir, NAME)?;
    ensure!(prior.ticks == 0 && !has_chunks(dir)?);
    let mut generated = None;
    for pass in 1..=2 {
        prepared
            .command
            .arg("--quickPlaySingleplayer")
            .arg(dir.file_name().unwrap());
        ensure!(Level::read(dir, NAME)? == prior);
        let started = Instant::now();
        super::launch(prepared, mc, generated.as_ref()).await?;
        let logs = safe_join(instance, Path::new("logs/latest.log"))?;
        let log = String::from_utf8_lossy(&read(&logs, 8 << 20)?).into_owned();
        // 26.3 logs each dimension individually, including during startup.
        let closing = log
            .rsplit_once("Stopping server")
            .context("Missing world shutdown")?
            .1;
        ensure!(closing.contains("Saving players") && closing.contains("Saving worlds"));
        for dimension in ["overworld", "the_end", "the_nether"] {
            ensure!(
                closing.contains(&format!(
                    "Saving chunks for level 'ServerLevel[{NAME}]'/minecraft:{dimension}"
                )),
                "Missing save for {dimension}"
            );
        }
        ensure!(!log.contains("Falling back to the default settings with a random world seed"));
        let after = Level::read(dir, NAME)?;
        eprintln!("QuickPlay pass {pass}: {prior:?} -> {after:?}");
        ensure!(after.ticks > prior.ticks && after.sha256 != prior.sha256 && has_chunks(dir)?);
        after.report("quickplay", pass, NAME, started);
        prior = after;
        if pass == 2 {
            break;
        }
        let mut next = request()?;
        if qa_modpack::enabled()
            && safe_join(instance, Path::new("mods/.connector"))?.try_exists()?
        {
            generated = Some(qa_modpack::connector_cache(instance, &next.pack)?);
        }
        next.offline = true;
        prepared = prepare(next, |_| {}).await?;
    }
    Ok(())
}
