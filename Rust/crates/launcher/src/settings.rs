use crate::memory;
use anyhow::{Context, Result, ensure};
use lm_io::{safe_join, write_atomic};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};
const VERSION: u64 = lm_io::PORTABLE_FORMAT as u64;

pub struct Settings {
    path: PathBuf,
    pub data: Value,
    source: Option<Vec<u8>>,
    deferred: bool,
}
fn read(path: &Path) -> Result<Option<Vec<u8>>> {
    if !path.try_exists()? {
        return Ok(None);
    }
    ensure!(
        path.metadata()?.len() < 16 << 20,
        "Слишком большой файл настроек"
    );
    Ok(Some(fs::read(path)?))
}
pub fn string<'a>(data: &'a Value, name: &str) -> &'a str {
    data[name].as_str().unwrap_or_default().trim()
}
fn normalize(mc: &Path, data: &mut Value) -> Result<()> {
    let defaults = json!({"schemaVersion":VERSION,"playerName":"","previousPlayerName":"","maxMemoryGb":memory::default_heap(),
        "memorySettingIsTheHeap":true,"memoryIsGlobal":true,"memoryByPack":{},"clientRelativePath":"",
        "addedPackRelativePaths":null,"hiddenPackRelativePaths":[],"ll8LocalVisibilityMigrated":true,"skinPath":"","selectedWorldRelativePath":""});
    let obj = data.as_object_mut().context("Неверный формат настроек")?;
    for canonical in defaults.as_object().unwrap().keys() {
        let keys: Vec<_> = obj
            .keys()
            .filter(|s| s.eq_ignore_ascii_case(canonical))
            .cloned()
            .collect();
        ensure!(keys.len() < 2, "Повторяющееся поле {canonical}");
        if let Some(old) = keys.first()
            && old != canonical
        {
            let v = obj.shift_remove(old).unwrap();
            obj.insert(canonical.clone(), v);
        }
    }
    ensure!(
        data.get("schemaVersion")
            .is_none_or(|v| v.as_u64().is_some_and(|n| n <= VERSION)),
        "Формат настроек новее версии лаунчера"
    );
    let current = string(data, "clientRelativePath").to_owned();
    let chosen = data["maxMemoryGb"].as_i64();
    let global = data["memoryIsGlobal"] == true && chosen.is_some();
    let convert = !global
        && chosen.is_some()
        && data.get("memorySettingIsTheHeap").is_none()
        && data["memorySettingIsWholeGame"] == true;
    let adjust = |name: &str, n: i64| {
        let value = n.clamp(0, i32::MAX as i64) as u32;
        if convert {
            value
                .saturating_sub(memory::Profile::read(mc, name).reserve(value))
                .max(2)
        } else {
            value
        }
    };
    let per_pack = data.get("memoryByPack").is_some();
    let mut selected = None;
    let mut legacy = json!({});
    if let Some(map) = data["memoryByPack"].as_object() {
        for (k, v) in map {
            let key = k.trim();
            if key.is_empty() {
                continue;
            }
            if let Some(n) = v.as_i64() {
                let gb = adjust(key, n);
                legacy[key] = gb.clamp(1, 128).into();
                if key.to_lowercase() == current.to_lowercase() {
                    selected = Some(gb)
                }
            }
        }
    }
    let memory = if global || (!per_pack && data["memoryChosenByPlayer"] != false) {
        chosen.map(|v| adjust(&current, v))
    } else if per_pack {
        selected
    } else {
        None
    };
    data["maxMemoryGb"] = memory
        .filter(|n| *n > 0)
        .unwrap_or_else(memory::default_heap)
        .min(memory::max_heap())
        .into();
    data["memoryByPack"] = legacy;
    for k in [
        "skinPath",
        "playerName",
        "previousPlayerName",
        "selectedWorldRelativePath",
        "clientRelativePath",
    ] {
        data[k] = string(data, k).into();
    }
    if data["ll8LocalVisibilityMigrated"] != true
        && let Ok(pack) = safe_join(mc, Path::new("Packs/LL8 Extended"))
        && (pack.join("portable-pack.json").is_file() || pack.join("mods").is_dir())
        && let Some(hidden) = data["hiddenPackRelativePaths"].as_array_mut()
    {
        hidden.retain(|s| {
            !s.as_str()
                .is_some_and(|v| v.eq_ignore_ascii_case("LL8 Extended"))
        });
    }
    for key in [
        "schemaVersion",
        "memorySettingIsTheHeap",
        "memoryIsGlobal",
        "ll8LocalVisibilityMigrated",
    ] {
        data[key] = defaults[key].clone();
    }
    if !data["hiddenPackRelativePaths"].is_array() {
        data["hiddenPackRelativePaths"] = json!([])
    }
    if data.get("addedPackRelativePaths").is_none() {
        data["addedPackRelativePaths"] = Value::Null
    }
    Ok(())
}
impl Settings {
    pub fn open(mc: &Path) -> Result<Self> {
        let path = safe_join(mc, Path::new("Personal/settings.json"))?;
        let source = read(&path)?;
        Self::from_bytes(mc, path, source)
    }
    fn from_bytes(mc: &Path, path: PathBuf, source: Option<Vec<u8>>) -> Result<Self> {
        let mut data = if let Some(bytes) = source.as_deref() {
            serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes))
                .context("Не удалось прочитать settings.json. Исходный файл сохранён.")?
        } else {
            json!({})
        };
        normalize(mc, &mut data)?;
        Ok(Self {
            path,
            data,
            source,
            deferred: false,
        })
    }
    /// A fresh launch can edit the entire settings document before any
    /// portable storage exists. Existing installations always save normally.
    #[cfg(feature = "desktop")]
    pub fn deferred(mc: &Path) -> Result<Self> {
        let path = safe_join(mc, Path::new("Personal/settings.json"))?;
        let mut settings = Self::from_bytes(mc, path, None)?;
        settings.deferred = true;
        Ok(settings)
    }
    #[cfg(feature = "desktop")]
    pub fn materialize(&mut self, mc: &Path) -> Result<()> {
        if self.deferred {
            ensure!(
                self.path == safe_join(mc, Path::new("Personal/settings.json"))?,
                "Изменился путь к настройкам"
            );
            // Keep edits in memory on failure so a retry cannot silently
            // overwrite a settings file restored while the launcher was open.
            self.persist()?;
            self.deferred = false;
        }
        Ok(())
    }
    /// Recovery is confined to startup. A changed file during the session
    /// is a conflict, and a newer valid schema must never be downgraded.
    #[cfg(feature = "desktop")]
    pub fn startup(mc: &Path) -> Result<(Self, Option<String>)> {
        let path = safe_join(mc, Path::new("Personal/settings.json"))?;
        let source = read(&path)?;
        let Some(bytes) = source.as_deref() else {
            return Ok((Self::from_bytes(mc, path, source)?, None));
        };
        let raw = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
        if serde_json::from_slice::<Value>(raw).is_ok() {
            return Ok((Self::from_bytes(mc, path, source)?, None));
        }
        let name = format!(
            "settings-corrupt-{}-{}.json",
            chrono::Utc::now().timestamp_micros(),
            std::process::id()
        );
        let backup = safe_join(mc, &Path::new("Personal/Backups").join(&name))?;
        ensure!(
            !backup.try_exists()?,
            "Резервная копия настроек уже существует"
        );
        write_atomic(&backup, bytes)?;
        ensure!(
            read(&backup)? == source,
            "Не удалось проверить резервную копию настроек"
        );
        let mut defaults = Self::from_bytes(mc, path.clone(), None)?;
        let replacement = serde_json::to_vec_pretty(&defaults.data)?;
        ensure!(
            read(&path)? == source,
            "Настройки изменились во время восстановления"
        );
        write_atomic(&path, &replacement)?;
        defaults.source = Some(replacement);
        Ok((defaults, Some(name)))
    }
    #[cfg(feature = "desktop")]
    pub fn get(&self, name: &str) -> &str {
        string(&self.data, name)
    }
    #[cfg(feature = "desktop")]
    pub fn skin_source(&self, mc: &Path) -> PathBuf {
        let source = Path::new(self.get("skinPath"));
        let relative = Path::new(self.get("skinRelativePath"));
        // Older versions keep the absolute path. Only rebase a file known
        // to have been selected inside this portable data tree.
        if !relative.as_os_str().is_empty()
            && source.is_absolute()
            && source.ends_with(Path::new("Minecraft").join(relative))
            && let Ok(path) = safe_join(mc, relative)
        {
            return path;
        }
        source.into()
    }
    #[cfg(feature = "desktop")]
    pub fn set_skin_source(&mut self, mc: &Path, path: &Path) -> Result<()> {
        let previous = self.data.clone();
        self.data["skinPath"] = path.to_str().context("Некорректный путь к скину")?.into();
        if let Ok(relative) = path.strip_prefix(mc)
            && safe_join(mc, relative).is_ok()
        {
            self.data["skinRelativePath"] = relative.to_string_lossy().into_owned().into();
        } else if let Some(object) = self.data.as_object_mut() {
            object.shift_remove("skinRelativePath");
        }
        if let Err(error) = self.save() {
            self.data = previous;
            return Err(error);
        }
        Ok(())
    }
    #[cfg(feature = "desktop")]
    pub fn commit_name(&mut self, name: &str) -> Result<bool> {
        let previous = self.get("playerName");
        if name == previous {
            return Ok(false);
        }
        let snapshot = self.data.clone();
        if !previous.is_empty() {
            self.data["previousPlayerName"] = previous.into();
        }
        self.data["playerName"] = name.into();
        if let Err(e) = self.save() {
            self.data = snapshot;
            return Err(e);
        }
        Ok(true)
    }
    pub fn save(&mut self) -> Result<()> {
        if self.deferred {
            return Ok(());
        }
        self.persist()
    }
    fn persist(&mut self) -> Result<()> {
        let previous = read(&self.path)?;
        ensure!(
            previous == self.source,
            "Настройки изменились на диске. Перезапустите лаунчер."
        );
        if let Some(bytes) = &previous {
            let value: Value =
                serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes))?;
            if value == self.data {
                return Ok(());
            }
            if value["schemaVersion"] != VERSION {
                let dir = self.path.parent().unwrap();
                let backup = safe_join(dir, Path::new("Backups/settings-before-rust.json"))?;
                if !backup.try_exists()? {
                    write_atomic(&backup, bytes)?;
                }
            }
        }
        let bytes = serde_json::to_vec_pretty(&self.data)?;
        write_atomic(&self.path, &bytes)?;
        self.source = Some(bytes);
        Ok(())
    }
    #[cfg(feature = "desktop")]
    pub fn membership(&self) -> Result<lm_packs::Membership> {
        Ok(serde_json::from_value(self.data.clone())?)
    }
    #[cfg(feature = "desktop")]
    pub fn set_membership(&mut self, m: &lm_packs::Membership) -> Result<()> {
        let values = serde_json::to_value(m)?;
        for (name, v) in values.as_object().unwrap() {
            self.data[name] = v.clone()
        }
        self.save()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn migration() -> Result<()> {
        let mut old = json!({"CLIENTRELATIVEPATH":" Z ", "memoryByPack":{"z":2}, "skinPath":"skin.png","extra":{"future":true}});
        normalize(Path::new("."), &mut old)?;
        assert_eq!(old["maxMemoryGb"], 2u32.min(memory::max_heap()));
        assert_eq!(old["skinPath"], "skin.png");
        assert_eq!(old["clientRelativePath"], "Z");
        assert!(old["addedPackRelativePaths"].is_null());
        assert_eq!(old["extra"]["future"], true);
        let orig = old.clone();
        normalize(Path::new("."), &mut old)?;
        assert_eq!(old, orig);
        Ok(())
    }
    #[test]
    fn explicit_empty_list_and_global_setting() -> Result<()> {
        let mut data = json!({"addedPackRelativePaths":[],"maxMemoryGb":1,"memoryIsGlobal":true,"memoryByPack":{"x":14},"clientRelativePath":"x"});
        normalize(Path::new("."), &mut data)?;
        assert_eq!(data["addedPackRelativePaths"], json!([]));
        assert_eq!(data["maxMemoryGb"], 1);
        Ok(())
    }
    #[test]
    #[cfg(feature = "desktop")]
    fn first_session_keeps_choices_in_memory_until_disk_is_needed() -> Result<()> {
        let mc = std::env::current_exe()?
            .parent()
            .unwrap()
            .join(format!("first-session-{}", std::process::id()));
        let mut settings = Settings::deferred(&mc)?;
        settings.commit_name("First")?;
        let skin = mc.with_file_name("Мой скин.png");
        settings.set_skin_source(&mc, &skin)?;
        let mut member = settings.membership()?;
        assert!(member.add("Test Pack"));
        member.client_relative_path = "Test Pack".into();
        settings.set_membership(&member)?;
        settings.data["maxMemoryGb"] = 1.into();
        settings.save()?;
        assert!(!mc.try_exists()?);

        let personal = mc.join("Personal");
        fs::create_dir_all(&personal)?;
        fs::write(&settings.path, b"{}")?;
        assert!(settings.materialize(&mc).is_err());
        settings.commit_name("Retry")?;
        assert_eq!(fs::read(&settings.path)?, b"{}");
        fs::remove_file(&settings.path)?;

        settings.materialize(&mc)?;
        let saved = Settings::open(&mc)?;
        assert_eq!(saved.get("playerName"), "Retry");
        assert_eq!(saved.skin_source(&mc), skin);
        assert!(saved.membership()?.contains("Test Pack"));
        assert_eq!(saved.get("clientRelativePath"), "Test Pack");
        assert_eq!(saved.data["maxMemoryGb"], 1);
        settings.commit_name("Next")?;
        assert_eq!(Settings::open(&mc)?.get("playerName"), "Next");
        fs::remove_file(&settings.path)?;
        fs::remove_dir(personal)?;
        fs::remove_dir(mc)?;
        Ok(())
    }
    #[test]
    fn repeated_saves_preserve_bytes_and_mtime_until_a_real_edit() -> Result<()> {
        let dir = std::env::current_exe()?
            .parent()
            .unwrap()
            .join(format!("settings-stable-{}", std::process::id()));
        let mut settings = Settings::open(&dir)?;
        settings.data["futureOption"] = json!({"custom": true});
        settings.save()?;
        let path = &settings.path;
        // A semantically identical document may carry BOM and user formatting.
        let mut original = vec![0xef, 0xbb, 0xbf];
        original.extend(serde_json::to_vec(&settings.data)?);
        fs::write(path, &original)?;
        let stamp = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        fs::File::options()
            .write(true)
            .open(path)?
            .set_modified(stamp)?;
        for _ in 0..3 {
            Settings::open(&dir)?.save()?;
            assert_eq!(fs::read(path)?, original);
            assert_eq!(fs::metadata(path)?.modified()?, stamp);
        }
        let mut edited = Settings::open(&dir)?;
        edited.data["playerName"] = "Updated".into();
        edited.save()?;
        let loaded = Settings::open(&dir)?;
        assert_eq!(loaded.data["playerName"], "Updated");
        assert_eq!(loaded.data["futureOption"]["custom"], true);
        assert_ne!(fs::metadata(path)?.modified()?, stamp);
        fs::remove_file(path)?;
        fs::remove_dir(path.parent().unwrap())?;
        fs::remove_dir(dir)?;
        Ok(())
    }
    #[test]
    fn disk_conflict() -> Result<()> {
        let dir = std::env::current_exe()?
            .parent()
            .unwrap()
            .join(format!("settings-{}", std::process::id()));
        let mut s = Settings::open(&dir)?;
        s.save()?;
        #[cfg(feature = "desktop")]
        {
            s.data["previousPlayerName"] = "Older".into();
            assert!(s.commit_name("FirstSteamName")?);
            assert_eq!(Settings::open(&dir)?.get("previousPlayerName"), "Older");
            assert!(!s.commit_name("FirstSteamName")?);
            assert!(s.commit_name("Second")?);
            assert_eq!(
                Settings::open(&dir)?.get("previousPlayerName"),
                "FirstSteamName"
            );
        }
        for sample in [b"broken".as_slice(), br#"{"schemaVersion":13}"#.as_slice()] {
            fs::write(&s.path, sample)?;
            assert!(s.save().is_err());
            #[cfg(feature = "desktop")]
            {
                assert!(s.commit_name("Lost").is_err());
                assert_eq!(s.get("playerName"), "Second");
            }
            assert!(Settings::open(&dir).is_err());
            assert_eq!(fs::read(&s.path)?, sample);
        }
        fs::remove_file(&s.path)?;
        fs::remove_dir(s.path.parent().unwrap())?;
        fs::remove_dir(dir)?;
        Ok(())
    }
}
