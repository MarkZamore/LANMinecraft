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
        let mut data = if let Some(bytes) = source.as_deref() {
            serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes))
                .context("Не удалось прочитать settings.json. Исходный файл сохранён.")?
        } else {
            json!({})
        };
        normalize(mc, &mut data)?;
        Ok(Self { path, data, source })
    }
    #[cfg(feature = "desktop")]
    pub fn get(&self, name: &str) -> &str {
        string(&self.data, name)
    }
    pub fn save(&mut self) -> Result<()> {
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
    fn disk_conflict() -> Result<()> {
        let dir = std::env::current_exe()?
            .parent()
            .unwrap()
            .join(format!("settings-{}", std::process::id()));
        let mut s = Settings::open(&dir)?;
        s.save()?;
        for sample in [b"broken".as_slice(), br#"{"schemaVersion":13}"#.as_slice()] {
            fs::write(&s.path, sample)?;
            assert!(s.save().is_err());
            assert!(Settings::open(&dir).is_err());
            assert_eq!(fs::read(&s.path)?, sample);
        }
        fs::remove_file(&s.path)?;
        fs::remove_dir(s.path.parent().unwrap())?;
        fs::remove_dir(dir)?;
        Ok(())
    }
}
