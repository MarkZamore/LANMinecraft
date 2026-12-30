use lm_io::{safe_join, write_atomic};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs,
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::OnceLock,
};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

const GIB: u64 = 1 << 30;
fn total() -> u64 {
    let mut m = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as _,
        ..Default::default()
    };
    // SAFETY: dwLength describes the initialized writable buffer.
    if unsafe { GlobalMemoryStatusEx(&mut m) } != 0 {
        m.ullTotalPhys
    } else {
        8 * GIB
    }
}
fn video() -> u32 {
    use windows_sys_extension::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
    static GB: OnceLock<u32> = OnceLock::new();
    *GB.get_or_init(|| {
        // SAFETY: the factory and adapters own their COM references and no borrowed
        // pointers outlive their respective adapter.
        unsafe {
            let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else {
                return 0;
            };
            let mut max = 0;
            for i in 0..32 {
                let Ok(adapter) = factory.EnumAdapters1(i) else {
                    break;
                };
                if let Ok(info) = adapter.GetDesc1()
                    && info.Flags & 2 == 0
                {
                    max = max.max(info.DedicatedVideoMemory as u64);
                }
            }
            ((max + GIB / 2) / GIB) as u32
        }
    })
}
fn allowed(bytes: u64) -> u32 {
    let mut gb = (bytes / GIB) as u32;
    if gb < 6 {
        gb = bytes.div_ceil(GIB) as u32
    }
    let reserve = if gb < 6 {
        (gb / 2).max(1)
    } else {
        (gb / 8).max(3)
    };
    gb.saturating_sub(reserve).clamp(1, 128)
}
pub fn max_heap() -> u32 {
    allowed(total())
}
fn initial(bytes: u64) -> u32 {
    let tier = match bytes.div_ceil(GIB) {
        20.. => 16,
        16.. => 12,
        12.. => 8,
        10.. => 6,
        8.. => 4,
        6.. => 3,
        4.. => 2,
        _ => 1,
    };
    tier.min(allowed(bytes))
}
pub fn default_heap() -> u32 {
    initial(total())
}
#[derive(Default)]
pub struct Profile {
    count: Option<usize>,
    older: bool,
    mod_mb: f64,
    assets_mb: f64,
    ai: u32,
    card: u32,
    measured: Option<(u32, u32)>,
}
fn json_at(p: &Path) -> Value {
    if !p.metadata().is_ok_and(|m| m.len() < 8 << 20) {
        return Value::Null;
    }
    fs::read(p)
        .ok()
        .and_then(|data| {
            serde_json::from_slice(data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&data)).ok()
        })
        .unwrap_or_default()
}
fn measure(folder: &Path, mut jars: Option<&mut Vec<PathBuf>>) -> u64 {
    let mut bytes = 0;
    let mut pending = vec![folder.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for item in entries.flatten() {
            let Ok(meta) = item.metadata() else { continue };
            if meta.file_attributes() & (0x400 | 4) != 0 {
                continue;
            }
            let file = item.path();
            if meta.is_dir() {
                pending.push(file);
                continue;
            }
            if let Some(ref mut files) = jars {
                if !file
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("jar"))
                {
                    continue;
                }
                files.push(file);
            }
            bytes += meta.len();
        }
    }
    bytes
}
fn nested(file: &Path) -> usize {
    let Ok(f) = fs::File::open(file) else {
        return 0;
    };
    let Ok(z) = zip::ZipArchive::new(f) else {
        return 0;
    };
    z.file_names()
        .filter(|s| {
            let name = s.to_ascii_lowercase();
            name.ends_with(".jar")
                && (name.starts_with("meta-inf/jars/") || name.starts_with("meta-inf/jarjar/"))
        })
        .count()
}
fn remember(path: &Path, cache: &mut Value, key: String, value: Value, limit: usize) {
    if cache.is_null() {
        *cache = json!({});
    }
    if let Some(map) = cache.as_object_mut() {
        map.shift_remove(&key);
        map.insert(key, value);
        while map.len() > limit {
            let oldest = map.keys().next().unwrap().clone();
            map.shift_remove(&oldest);
        }
        if let Ok(bytes) = serde_json::to_vec_pretty(cache) {
            let _ = write_atomic(path, &bytes);
        }
    }
}
fn key(name: &str, card: u32) -> String {
    format!(
        "{}|card={}|ram={}",
        name.trim().to_lowercase(),
        if card > 0 { card as i64 } else { -1 },
        total() / GIB
    )
}
impl Profile {
    pub fn read(mc: &Path, name: &str) -> Self {
        if name.trim().is_empty() {
            return Self::default();
        }
        let Ok(dir) = safe_join(mc, Path::new(&format!("Packs/{name}"))) else {
            return Self::default();
        };
        let mut p = Self {
            card: video(),
            ..Self::default()
        };
        if let Ok(path) = safe_join(mc, Path::new("Personal/memory-measurements.json")) {
            let list = json_at(&path);
            if let Some(values) = list[key(name, p.card)].as_array() {
                for item in values {
                    if let Ok(s) = serde_json::from_value::<Session>(item.clone())
                        && s.valid()
                    {
                        let (lo, hi) = p.measured.unwrap_or_default();
                        p.measured = Some((
                            lo.max(s.resident_mb.saturating_sub(s.heap_mb)),
                            hi.max(s.committed_mb - s.heap_mb),
                        ));
                    }
                }
            }
        }
        if !dir.is_dir() {
            return p;
        }
        let read = |s: &str| {
            safe_join(&dir, Path::new(s))
                .map(|f| json_at(&f))
                .unwrap_or_default()
        };
        p.older = read("portable-pack.json")["minecraftVersion"]
            .as_str()
            .and_then(|v| v.strip_prefix("1."))
            .and_then(|v| v.split('.').next()?.parse::<u32>().ok())
            .is_some_and(|v| v < 13);
        p.ai = read("launcher/local-ai.json")["reserveMemoryMb"]
            .as_u64()
            .unwrap_or_default()
            .min(128 << 10) as u32;
        let mut files = Vec::new();
        let Ok(mods) = safe_join(&dir, Path::new("mods")) else {
            return p;
        };
        let bytes = measure(&mods, Some(&mut files));
        p.mod_mb = bytes as f64 / 1048576.;
        p.assets_mb = ["resourcepacks", "shaderpacks"]
            .iter()
            .filter_map(|s| safe_join(&dir, Path::new(s)).ok())
            .map(|d| measure(&d, None))
            .sum::<u64>() as f64
            / 1048576.;
        let key = format!("{}|{}|{bytes}", mods.display(), files.len());
        let Ok(file) = safe_join(mc, Path::new("Personal/pack-weights.json")) else {
            return p;
        };
        let mut cache = json_at(&file);
        let extra = cache[&key]
            .as_u64()
            .filter(|v| *v <= 1_000_000)
            .unwrap_or_else(|| {
                let n = files.iter().map(|f| nested(f) as u64).sum::<u64>();
                remember(&file, &mut cache, key, n.into(), 24);
                n
            });
        p.count = Some(files.len() + extra as usize);
        p
    }
    fn spill(&self) -> u32 {
        if self.card == 0 || self.count.is_none() {
            return 0;
        }
        let wanted = if self.older { 512. } else { 2048. }
            + self.count.unwrap_or(0) as f64 * 7.819
            + self.assets_mb * 12.;
        ((wanted / 1024. - self.card as f64).ceil() as u32).min(4)
    }
    pub fn reserve(&self, budget: u32) -> u32 {
        if self.count.is_none() && self.measured.is_none() {
            return ((budget / 2).clamp(2, 8) + self.ai.div_ceil(1024)).min(127);
        }
        let mut mb = match self.count {
            Some(count) => {
                (if self.older { 768. } else { 1024. })
                    + count as f64 * 3.909
                    + self.mod_mb * 1.2
                    + self.assets_mb * 0.5
                    + self.spill() as f64 * 1024.
            }
            None => self.measured.unwrap_or_default().1 as f64,
        };
        if let Some((lo, hi)) = self.measured {
            mb = mb.max(lo as f64 * 1.1).min(hi as f64);
        }
        (((mb + self.ai as f64) / 1024.).ceil() as u32).clamp(1, 127)
    }
    pub fn recommendation(&self, bytes: u64) -> u32 {
        let wanted = match self.count {
            Some(n) => (((if self.older { 1024. } else { 2048. }) + n as f64 * 9.383) / 1024.)
                .round() as u32,
            None if self.measured.is_some() => 10,
            None => {
                let whole = ((bytes as f64 / GIB as f64 * 2. / 3.).round() as u32).max(2);
                whole.saturating_sub((whole / 2).clamp(2, 8))
            }
        };
        let gb = (bytes / GIB) as u32;
        let whole = gb.saturating_sub((gb / 4).max(3)).clamp(2, 128);
        wanted
            .clamp(2, 20)
            .min(whole.saturating_sub(self.reserve(whole)).max(2))
            .min(allowed(bytes))
    }
    pub fn describe(&self, heap: u32) -> (u32, String) {
        let max = max_heap();
        let extra = self.reserve(128);
        let spill = self.spill();
        let text = if self.measured.is_none() && spill > 0 {
            format!(
                "Выделено {heap} ГБ; нехватка видеопамяти займёт ещё {spill} ГБ ОЗУ (максимум {max} ГБ)."
            )
        } else {
            format!("Память игры: {heap} ГБ + около {extra} ГБ дополнительно; максимум {max} ГБ.")
        };
        (self.recommendation(total()), text)
    }
}
#[derive(Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Session {
    committed_mb: u32,
    resident_mb: u32,
    heap_mb: u32,
    minutes: u32,
    when: String,
}
impl Session {
    fn valid(&self) -> bool {
        self.minutes >= 10
            && self.committed_mb > self.heap_mb
            && self.heap_mb > 0
            && self.resident_mb.saturating_mul(2) >= self.committed_mb
            && (self.heap_mb <= 1024 || self.heap_mb > 4096)
    }
    pub fn sample(&mut self, pid: u32) {
        use windows_sys::Win32::{
            Foundation::CloseHandle,
            System::{
                ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX},
                Threading::{OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_VM_READ},
            },
        };
        // SAFETY: no remote memory is dereferenced, counters use the declared EX buffer size.
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, 0, pid);
            if handle.is_null() {
                return;
            }
            let mut m: PROCESS_MEMORY_COUNTERS_EX = std::mem::zeroed();
            m.cb = std::mem::size_of_val(&m) as u32;
            if K32GetProcessMemoryInfo(
                handle,
                (&mut m as *mut PROCESS_MEMORY_COUNTERS_EX).cast(),
                m.cb,
            ) != 0
            {
                self.committed_mb = self.committed_mb.max((m.PrivateUsage >> 20) as u32);
                self.resident_mb = self.resident_mb.max((m.WorkingSetSize >> 20) as u32);
            }
            CloseHandle(handle);
        }
    }
    pub fn finish(mut self, mc: &Path, pack: &str, heap: u32, minutes: u32) {
        self.minutes = minutes;
        self.heap_mb = heap * 1024;
        self.when = chrono::Local::now().to_rfc3339();
        if !self.valid() {
            return;
        }
        let Ok(file) = safe_join(mc, Path::new("Personal/memory-measurements.json")) else {
            return;
        };
        let k = key(pack, video());
        let mut cache = json_at(&file);
        let mut items: Vec<Session> = serde_json::from_value(cache[&k].clone()).unwrap_or_default();
        items.retain(|s| s.valid());
        items.push(self);
        items.drain(..items.len().saturating_sub(5));
        remember(&file, &mut cache, k, json!(items), 12);
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tiers() {
        for (gb, expected) in [
            (2, 1),
            (4, 2),
            (6, 3),
            (8, 4),
            (10, 6),
            (12, 8),
            (16, 12),
            (20, 16),
            (32, 16),
        ] {
            assert_eq!(initial(gb * GIB - 1), expected);
        }
        assert_eq!(allowed(5 * GIB + 1), 3);
        assert_eq!(allowed(16 * GIB - 1), 12);
        assert_eq!(allowed(256 * GIB), 128);
    }
    #[test]
    fn old_and_new() {
        let mut p = Profile {
            count: Some(0),
            ..Default::default()
        };
        assert_eq!(p.recommendation(32 * GIB), 2);
        p.count = Some(900);
        assert_eq!(p.recommendation(32 * GIB), 10);
        p.older = true;
        assert_eq!(p.recommendation(32 * GIB), 9);
        assert_eq!(p.reserve(24), 5);
        p.measured = Some((3072, 4120));
        p.ai = 2048;
        assert_eq!(p.reserve(24), 7);
    }
    #[test]
    fn rejects_short_or_paging() {
        let mut s = Session {
            minutes: 10,
            heap_mb: 6144,
            resident_mb: 6144,
            committed_mb: 9000,
            ..Default::default()
        };
        assert!(s.valid());
        s.minutes = 9;
        assert!(!s.valid());
        s.minutes = 11;
        s.resident_mb = 3500;
        assert!(!s.valid());
        s.resident_mb = 6144;
        s.heap_mb = 4096;
        assert!(!s.valid());
    }
}
