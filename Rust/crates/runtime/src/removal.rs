//! A removal preview is a ceiling. Recompute ownership after the selected packs have gone.
use crate::{Descriptor, catalog, live_sessions, store::*};
use anyhow::{Context, Result, ensure};
use lm_io::safe_join;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, INVALID_HANDLE_VALUE},
    System::{Diagnostics::ToolHelp::*, Threading::*},
};

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct JavaRemoval {
    owned: BTreeMap<PathBuf, (String, u32, String)>,
}

fn idle(path: &Path) -> bool {
    let prefix = format!("{}\\", path.to_string_lossy().to_uppercase());
    // SAFETY: snapshot and process handles are owned and closed here. Query only image paths.
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return false;
        }
        let mut p = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut ok = Process32FirstW(snap, &mut p);
        let mut free = ok != 0;
        while ok != 0 {
            let n = p
                .szExeFile
                .iter()
                .position(|x| *x == 0)
                .unwrap_or(p.szExeFile.len());
            let exe = String::from_utf16_lossy(&p.szExeFile[..n]).to_ascii_lowercase();
            if matches!(exe.as_str(), "java.exe" | "javaw.exe") {
                let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, p.th32ProcessID);
                if h.is_null() {
                    free = false;
                    break;
                }
                let mut buffer = vec![0u16; 32768];
                let mut count = buffer.len() as u32;
                let found = QueryFullProcessImageNameW(h, 0, buffer.as_mut_ptr(), &mut count) != 0;
                CloseHandle(h);
                if !found
                    || String::from_utf16_lossy(&buffer[..count as usize])
                        .to_uppercase()
                        .starts_with(&prefix)
                {
                    free = false;
                    break;
                }
            }
            ok = Process32NextW(snap, &mut p);
        }
        CloseHandle(snap);
        free
    }
}
pub(super) fn ordinary(root: &Path) -> Result<()> {
    let mut stack = vec![root.to_owned()];
    while let Some(folder) = stack.pop() {
        for item in fs::read_dir(&folder)? {
            let item = item?;
            let path = safe_join(&folder, Path::new(&item.file_name()))?;
            let name = item.file_name().to_string_lossy().to_lowercase();
            ensure!(!matches!(
                name.as_str(),
                "resourcepacks" | "texturepacks" | "shaderpacks" | "saves" | "level.dat" | ".git"
            ));
            if path.is_dir() {
                stack.push(path);
            }
        }
    }
    Ok(())
}
fn subdirs(mc: &Path, folder: &str) -> Result<Vec<PathBuf>> {
    let root = safe_join(mc, Path::new(folder))?;
    let mut dirs = Vec::new();
    if root.try_exists()? {
        for item in fs::read_dir(&root)? {
            let path = safe_join(&root, Path::new(&item?.file_name()))?;
            if path.is_dir() {
                dirs.push(path);
            }
        }
    }
    Ok(dirs)
}
fn id_ok(id: &str) -> bool {
    id.strip_prefix("temurin-").is_some_and(|s| {
        s.starts_with(|c: char| c.is_ascii_digit())
            && s.bytes()
                .all(|c| c.is_ascii_alphanumeric() || b".+-".contains(&c))
    })
}
impl JavaRemoval {
    /// Ambiguous user data must never prevent pack removal or nominate a Java directory.
    pub fn plan(mc: &Path, removed_names: &[String]) -> Result<Self> {
        ensure!(mc.is_absolute());
        Ok(Self::inspect(mc, removed_names).unwrap_or_default())
    }
    pub fn majors(&self) -> Vec<u32> {
        self.owned
            .values()
            .map(|(_, n, _)| *n)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }
    fn inspect(mc: &Path, removed_names: &[String]) -> Result<Self> {
        let Some(doc) = catalog::verified_cache(mc, crate::source_release()) else {
            return Ok(Self::default());
        };
        let catalog = &doc["javaCatalog"];
        let pins = catalog["releases"]
            .as_array()
            .context("Нет каталога Java")?;
        let mut needed = BTreeSet::new();
        let excluded: BTreeSet<_> = removed_names.iter().map(|s| s.to_uppercase()).collect();
        for pack in subdirs(mc, "Packs")? {
            let name = pack
                .file_name()
                .and_then(|s| s.to_str())
                .context("Сборка без имени")?
                .to_uppercase();
            if excluded.contains(&name) {
                continue;
            }
            if fs::read_dir(&pack)?.next().is_none() {
                continue;
            }
            let d = Descriptor::read(&pack)?;
            let major = d
                .java
                .or_else(|| catalog::major_for(catalog, &d.game))
                .context("Неизвестная версия Java")?;
            let pin = pins
                .iter()
                .find(|p| p["majorVersion"] == major)
                .context("Нет дистрибутива Java")?;
            needed.insert(text(pin, "runtimeId")?.to_lowercase());
            for rel in [
                format!("Launcher/PackRuntimes/{name}/.portable-runtime.json"),
                format!("Launcher/Runtimes/{name}/.portable-runtime.json"),
                format!(
                    "Launcher/Components/packs/{}/selection.json",
                    sha256(name.as_bytes())
                ),
            ] {
                let file = safe_join(mc, Path::new(&rel))?;
                if file.try_exists()? {
                    needed.insert(
                        text(&json_file(&file, 32 << 20)?, "javaRuntimeId")?.to_lowercase(),
                    );
                }
            }
        }
        let mut plan = Self::default();
        for (folder, marker, archive) in [
            (
                "Launcher/JavaRuntimes/runtime/windows-x64",
                ".portable-java.json",
                false,
            ),
            (
                "Launcher/ManagedComponents/java-runtime",
                ".portable-java-archive.json",
                true,
            ),
        ] {
            for dir in subdirs(mc, folder)? {
                let path = safe_join(&dir, Path::new(marker))?;
                if !path.try_exists()? {
                    continue;
                }
                let saved = json_file(&path, 64 << 10)?;
                let id = text(&saved, "RuntimeId")?;
                if saved["SchemaVersion"] != 1 || !id_ok(id) || needed.contains(&id.to_lowercase())
                {
                    continue;
                }
                let hash = text(&saved, "ArchiveSha256")?;
                verify_hex(hash, 64)?;
                let major = if archive {
                    u32::try_from(saved["MajorVersion"].as_u64().context("Нет версии Java")?)?
                } else {
                    let version = text(&saved, "JavaVersion")?;
                    version
                        .strip_prefix("1.")
                        .unwrap_or(version)
                        .split('.')
                        .next()
                        .context("Нет номера Java")?
                        .parse::<u32>()?
                };
                if major == 0
                    || pins.iter().any(|p| {
                        p["runtimeId"] == id
                            && (p["archiveSha256"] != hash || p["majorVersion"] != major)
                    })
                {
                    continue;
                }
                let name = dir.file_name().and_then(|s| s.to_str()).unwrap_or_default();
                if archive {
                    let file =
                        safe_join(&dir, Path::new(segment(text(&saved, "ArchiveFileName")?)?))?;
                    if name != id.replace('+', "_")
                        || fs::read_dir(&dir)?.count() != 2
                        || !matches(&file, None, Some(hash))
                    {
                        continue;
                    }
                } else {
                    if name != id && name != format!("java-{major}") {
                        continue;
                    }
                    if !idle(&dir) || ordinary(&dir).is_err() {
                        needed.insert(id.to_lowercase());
                        continue;
                    }
                }
                plan.owned
                    .insert(dir, (id.to_owned(), major, hash.to_owned()));
            }
        }
        plan.owned
            .retain(|_, (id, _, _)| !needed.contains(&id.to_lowercase()));
        Ok(plan)
    }

    /// Must run under the shared-runtime lease, after deleting the pack and its receipts.
    pub fn remove_under_lease(&self, mc: &Path) -> Result<Vec<PathBuf>> {
        if self.owned.is_empty() {
            return Ok(Vec::new());
        }
        let gate = safe_join(mc, Path::new("Launcher/JavaRuntimes/.java-cache.lock"))?;
        let Ok(_lock) = file_lock(&gate) else {
            return Ok(self.owned.keys().cloned().collect());
        };
        let next = Self::plan(mc, &[])?;
        let mut retained = Vec::new();
        for (path, owner) in &self.owned {
            if next.owned.get(path) != Some(owner)
                || !live_sessions(mc)?.is_empty()
                || safe_join(mc, path.strip_prefix(mc)?)? != *path
                || ordinary(path).is_err()
                || fs::remove_dir_all(path).is_err()
            {
                retained.push(path.clone());
            }
        }
        Ok(retained)
    }
}

#[test]
fn rejects_unowned_java_ids() {
    assert!(id_ok("temurin-17.0.20.1+1"));
    for id in ["jdk-17", "temurin-.", "temurin-1/../../..", "temurin-abc"] {
        assert!(!id_ok(id));
    }
}
