//! A synthetic, version-specific world for the ignored 26.3 QuickPlay test.
//! Only metadata is seeded. The client creates every actual player and chunk.
use super::*;
use flate2::{Compression, read::GzDecoder, write::GzEncoder};

const NAME: &str = "QuickPlay-QA";
const DATA_VERSION: i32 = 5023;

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

fn seed(dir: &Path) -> Result<()> {
    Nbt::write(&dir.join("level.dat"), |root| {
        root.compound("Data", |d| {
            d.text("LevelName", NAME);
            d.tag(3, "DataVersion", &DATA_VERSION.to_be_bytes());
            d.tag(3, "version", &19133i32.to_be_bytes());
            d.tag(3, "GameType", &1i32.to_be_bytes());
            d.tag(4, "Time", &0i64.to_be_bytes());
            d.compound("Version", |v| {
                v.text("Name", "26.3");
                v.text("Series", "main");
                v.tag(3, "Id", &DATA_VERSION.to_be_bytes());
                v.tag(1, "Snapshot", &[0]);
            });
            d.compound("DataPacks", |p| {
                p.tag(9, "Enabled", &[8, 0, 0, 0, 1]);
                p.name("vanilla");
                p.tag(9, "Disabled", &[8, 0, 0, 0, 0]);
            });
        });
    })?;
    Nbt::write(&dir.join("data/minecraft/world_gen_settings.dat"), |root| {
        root.tag(3, "DataVersion", &DATA_VERSION.to_be_bytes());
        root.compound("data", |d| {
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
        });
    })
}

#[derive(Debug, PartialEq)]
struct Level {
    sha256: String,
    ticks: i64,
}
impl Level {
    fn read(dir: &Path) -> Result<Self> {
        let bytes = read(&safe_join(dir, Path::new("level.dat"))?, 1 << 20)?;
        let mut raw = Vec::new();
        GzDecoder::new(bytes.as_slice())
            .take(2 << 20)
            .read_to_end(&mut raw)?;
        ensure!(raw.windows(NAME.len()).any(|s| s == NAME.as_bytes()));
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
}

fn has_chunks(dir: &Path) -> Result<bool> {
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
    request: impl Fn() -> LaunchRequest,
) -> Result<()> {
    let saves = safe_join(instance, Path::new("saves"))?;
    let world = OwnedPath::directory(&saves, NAME)?;
    let dir = &world.0;
    seed(dir)?;
    let mut prior = Level::read(dir)?;
    ensure!(prior.ticks == 0 && !has_chunks(dir)?);
    for pass in 1..=2 {
        prepared
            .command
            .arg("--quickPlaySingleplayer")
            .arg(dir.file_name().unwrap());
        ensure!(Level::read(dir)? == prior);
        super::launch(prepared, mc).await?;
        let logs = safe_join(instance, Path::new("logs/latest.log"))?;
        let log = String::from_utf8_lossy(&read(&logs, 8 << 20)?).into_owned();
        ensure!(
            log.contains("Saving players") && log.contains("All dimensions are saved"),
            "Incomplete save"
        );
        ensure!(!log.contains("Falling back to the default settings with a random world seed"));
        let after = Level::read(dir)?;
        eprintln!("QuickPlay pass {pass}: {prior:?} -> {after:?}");
        ensure!(after.ticks > prior.ticks && after.sha256 != prior.sha256 && has_chunks(dir)?);
        prior = after;
        if pass == 2 {
            break;
        }
        let mut next = request();
        next.offline = true;
        prepared = prepare(next, |_| {}).await?;
    }
    Ok(())
}
