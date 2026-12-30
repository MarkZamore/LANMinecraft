//! Live catalogue QA by a published matrix key. The independent manifest
//! snapshot bounds downloads and supplies the exact local seed allow-list.
use super::*;
use std::{
    collections::BTreeSet,
    net::{SocketAddrV4, TcpListener},
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    sync::atomic::{AtomicBool, Ordering},
};

const ATM9: &str = "All the Mods 9 Modified";
const ATM9_MANIFEST: &str = "eaf055d2e0c88bf0acf96ca681eedc54524921365cef2b23f5e70e74305bba0b";
const ATM9_RECEIPT: &str = "1f26d3cb3e982096edd248b26848444563ef618d0fdd99751356736d2abe2b86";

#[derive(serde::Deserialize)]
struct Pin {
    name: String,
    revision: String,
    manifest: String,
    files: usize,
    bytes: u64,
    hash: String,
    descriptor: String,
}
pub(super) fn enabled() -> bool {
    std::env::var("LM_RUNTIME_MATRIX").is_ok_and(|id| !id.is_empty())
}
fn project() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .unwrap()
}
fn selected() -> Result<(String, Pin)> {
    let id = std::env::var("LM_RUNTIME_MATRIX")?;
    let path = safe_join(
        project(),
        Path::new("Program/Docs/RustMigration/PACK-MATRIX-SHA256.json"),
    )?;
    let list = json_file(&path, 1 << 20)?;
    let pin: Pin = serde_json::from_value(
        list.get(&id)
            .context("No matching QA matrix revision")?
            .clone(),
    )?;
    segment(&pin.name)?;
    Ok((id, pin))
}
pub(super) fn name() -> Result<String> {
    Ok(selected()?.1.name)
}

pub(super) async fn prepare(mc: &Path) -> Result<lm_packs::PreparedPack> {
    let (id, pin) = selected()?;
    let ai = id == "minecraft-6";
    ensure!(
        ai == (std::env::var("LM_RUNTIME_ATM9").as_deref() == Ok("1")),
        "ATM9 Modified requires its own registered QA cache and flag"
    );
    let _objects = if ai {
        ensure!(pin.name == ATM9 && pin.manifest == ATM9_MANIFEST && !qa_agent::enabled());
        verify_seed(mc)?
    } else {
        Vec::new()
    };
    let lib = lm_packs::Library::new(mc.parent().unwrap())?;
    let http = lm_io::Http::new()?;
    let cancel = AtomicBool::new(false);
    let catalog = lib.refresh_catalog(&http).await?;
    let entry = catalog
        .find(&pin.name)
        .context("Pack missing in current catalogue")?;
    let source = lib
        .source(&catalog, &pin.name)?
        .context("Missing pack origin")?;
    ensure!(catalog.online && entry.accepts_id(&id) && source == entry.source);
    ensure!(source.owner == "MarkZamore" && source.tag == "pack-latest");
    let url = format!(
        "https://github.com/{}/{}/releases/download/{}/pack-manifest.json?qa={}",
        source.owner,
        source.repo,
        source.tag,
        nonce()
    );
    let raw = http.get(&url, 16 << 20, &cancel).await?;
    ensure!(
        sha256(&raw) == pin.manifest,
        "The pack manifest changed since PACK-MATRIX-SHA256"
    );
    let manifest: Value =
        serde_json::from_slice(raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&raw))?;
    let files: Vec<lm_packs::PackFile> = serde_json::from_value(manifest["files"].clone())?;
    ensure!(
        manifest["revision"] == pin.revision
            && files.len() == pin.files
            && files.iter().map(|f| f.size_bytes).sum::<u64>() == pin.bytes
    );
    ensure!(
        ai == manifest["requiredLauncherFeatures"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|v| v.as_str().is_some_and(|s| s.starts_with("local-ai-"))),
        "Local AI packages require their own registered QA cache"
    );
    let dest = safe_join(mc, &Path::new("Packs").join(&pin.name))?;
    fs::create_dir_all(&dest)?;
    let roots = [
        safe_join(project(), &Path::new("LocalSources").join(&pin.name))?,
        safe_join(project(), &Path::new("Minecraft/Packs").join(&pin.name))?,
    ];
    let mut missing = BTreeSet::new();
    let mut jars = 0;
    for file in &files {
        let rel = Path::new(&file.path);
        ensure!(!file.path.split('/').any(|s| s.eq_ignore_ascii_case(".git")));
        verify_hex(&file.sha256, 64)?;
        let path = safe_join(&dest, rel)?;
        let verified = |f: &Path| matches(f, Some(file.size_bytes), Some(&file.sha256));
        if file.path.starts_with("mods/") && file.path.ends_with(".jar") {
            jars += 1;
        }
        if verified(&path) {
            continue;
        }
        let mut copied = false;
        for root in &roots {
            if !root.is_dir() {
                continue;
            }
            let from = safe_join(root, rel)?;
            if verified(&from) {
                fs::create_dir_all(path.parent().unwrap())?;
                fs::copy(&from, &path)?;
                ensure!(verified(&path));
                copied = true;
                break;
            }
        }
        if !copied {
            missing.insert(file.path.as_str());
        }
    }
    let estimate = manifest["assets"]
        .as_array()
        .context("Missing assets")?
        .iter()
        .filter(|a| {
            a["covers"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|p| p.as_str().is_some_and(|s| missing.contains(s)))
        })
        .map(|a| a["sizeBytes"].as_u64().unwrap_or(pin.bytes))
        .sum::<u64>();
    eprintln!(
        "{id} {} of {} files seeded, missing assets {estimate} bytes, {jars} JARs",
        pin.files - missing.len(),
        pin.files
    );
    let maximum = std::env::var("LM_RUNTIME_MATRIX_MAX_DOWNLOAD_MIB")
        .map_or(Ok(256), |limit| limit.parse::<u64>())?;
    ensure!(
        maximum <= 1600 && estimate <= maximum << 20,
        "Large download not scheduled"
    );
    ensure!(!ai || missing.is_empty(), "Incomplete ATM9 source set");
    let result = lib
        .prepare(
            &catalog,
            &pin.name,
            &http,
            &|p| {
                // All pinned inputs are already present. Stop at the initial
                // transfer estimate before a second manifest can fetch AI data.
                if ai && p.total > 0 {
                    cancel.store(true, Ordering::Release);
                }
            },
            &cancel,
        )
        .await?;
    ensure!(
        result.warning.is_none()
            && result.pack_dir == dest
            && result.revision.as_deref() == Some(pin.revision.as_str())
            && result.hash == pin.hash
    );
    ensure!(crate::descriptor_summary(&dest)?.1 == pin.descriptor);
    ensure!(result.reserve_memory_mb() == if ai { 3072 } else { 0 });
    for file in files
        .iter()
        .filter(|f| f.path.starts_with("mods/") && f.path.ends_with(".jar"))
    {
        let target = safe_join(&result.instance_dir, Path::new(&file.path))?;
        ensure!(matches(&target, Some(file.size_bytes), Some(&file.sha256)));
    }
    eprintln!(
        "{id} {} {} pack hash {}",
        pin.name, pin.revision, result.hash
    );
    Ok(result)
}

// The seed script copies six independently verified objects. The pinned
// receipt names every allowed QA object and contains no user data or paths.
fn verify_seed(mc: &Path) -> Result<Vec<File>> {
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_SHARE_READ, GetFileInformationByHandle,
    };
    let runtime = safe_join(
        project(),
        Path::new("artifacts/agent-runs/rust-migration/runtime"),
    )?;
    ensure!(mc == safe_join(&runtime, Path::new("Игра QA/Minecraft"))?);
    ensure!(read(&safe_join(&runtime, Path::new("Игра QA/.runtime-qa"))?, 32)? == b"lm-runtime-qa");
    ensure!(
        idle_ollama()?
            && !safe_join(mc, Path::new("Personal/Home/.ollama"))?.try_exists()?
            && !safe_join(mc, Path::new("Personal/Home/AppData/Local/Verity"))?.try_exists()?
    );
    let raw = read(&safe_join(&runtime, Path::new("atm9-qa.json"))?, 4096)?;
    ensure!(sha256(&raw) == ATM9_RECEIPT, "Unregistered AI seed");
    let receipt: Value = serde_json::from_slice(&raw)?;
    let files = receipt["files"].as_object().context("Missing inventory")?;
    let cache = safe_join(mc, Path::new("Launcher/LocalAI"))?;
    ensure!(files.len() == 6 && !safe_join(&cache, Path::new("models/manifests"))?.try_exists()?);
    let mut held = Vec::new();
    for (name, size) in files {
        let path = safe_join(&cache, Path::new(name))?;
        let hash = name
            .strip_prefix("models/blobs/sha256-")
            .or_else(|| name.strip_prefix("downloads/")?.strip_suffix(".zip"))
            .context("Unexpected cache object")?;
        verify_hex(hash, 64)?;
        let file = File::options()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&path)?;
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: the read handle remains live throughout Library::prepare.
        ensure!(
            unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } != 0
                && info.nNumberOfLinks == 1
                && info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT == 0
                && matches(&path, size.as_u64(), Some(hash)),
            "Unverified or shared AI object"
        );
        held.push(file);
    }
    Ok(held)
}

fn idle_ollama() -> Result<bool> {
    use windows_sys::Win32::{
        Foundation::{ERROR_NO_MORE_FILES, GetLastError, INVALID_HANDLE_VALUE},
        System::Diagnostics::ToolHelp::*,
    };
    // SAFETY: read only executable names from an owned snapshot, never
    // open, stop or send anything to an unrelated process.
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        ensure!(snap != INVALID_HANDLE_VALUE);
        let mut p = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut ok = Process32FirstW(snap, &mut p);
        while ok != 0 {
            let n = p
                .szExeFile
                .iter()
                .position(|v| *v == 0)
                .unwrap_or(p.szExeFile.len());
            let name = String::from_utf16_lossy(&p.szExeFile[..n]).to_ascii_lowercase();
            if name.starts_with("ollama") || name == "llama-server.exe" {
                CloseHandle(snap);
                return Ok(false);
            }
            ok = Process32NextW(snap, &mut p);
        }
        let end = GetLastError();
        CloseHandle(snap);
        ensure!(end == ERROR_NO_MORE_FILES);
        Ok(true)
    }
}

fn check_memory() -> Result<()> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut memory = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: the buffer is initialized to the size declared above.
    ensure!(
        unsafe { GlobalMemoryStatusEx(&mut memory) } != 0 && memory.ullAvailPhys >= 13 << 30,
        "ATM9 QA needs 8 GiB for the JVM, 3 GiB for the model and 2 GiB of headroom"
    );
    Ok(())
}

pub(super) fn configure_ai(req: &mut LaunchRequest, pack: &lm_packs::PreparedPack) -> Result<()> {
    check_memory()?;
    ensure!(
        req.name()? == ATM9
            && req.steam_id == 0
            && req.instance == pack.instance_dir
            && pack.reserve_memory_mb() == 3072
            && idle_ollama()?
    );
    req.heap_gb = 8;
    req.environment = pack.prepare_ai(&safe_join(&req.minecraft, Path::new("Personal/Home"))?)?;
    let context = json_file(
        &safe_join(
            &req.instance,
            Path::new("launcher-runtime/launch-context.json"),
        )?,
        65536,
    )?;
    let vars = &req.environment;
    ensure!(
        vars.len() == 5
            && vars["OLLAMA_NO_CLOUD"] == "true"
            && vars["OLLAMA_MAX_LOADED_MODELS"] == "1"
            && vars["OLLAMA_NUM_PARALLEL"] == "1"
            && Path::new(&vars["OLLAMA_MODELS"])
                == safe_join(&req.minecraft, Path::new("Launcher/LocalAI/models"))?
            && context["values"]["localAi.endpoint"] == format!("http://{}", vars["OLLAMA_HOST"])
    );
    Ok(())
}

pub(super) fn check_ai(prepared: &PreparedGame) -> Result<Option<SocketAddrV4>> {
    let req = &prepared.request;
    if req.environment.is_empty() {
        return Ok(None);
    }
    check_memory()?;
    let addr = req.environment["OLLAMA_HOST"].parse::<SocketAddrV4>()?;
    ensure!(addr.ip() == &std::net::Ipv4Addr::LOCALHOST && !matches!(addr.port(), 0 | 11434));
    let mut env = prepared
        .command
        .get_envs()
        .filter_map(|(k, v)| Some((k.to_str()?, v?.to_str()?)))
        .collect::<std::collections::BTreeMap<_, _>>();
    for (k, v) in &req.environment {
        ensure!(env.remove(k.as_str()) == Some(v.as_str()));
    }
    let home = safe_join(&req.minecraft, Path::new("Personal/Home"))?;
    for (k, path) in [
        ("USERPROFILE", home.clone()),
        ("HOME", home.clone()),
        ("LOCALAPPDATA", home.join("AppData/Local")),
        ("APPDATA", home.join("AppData/Roaming")),
    ] {
        ensure!(Path::new(env[k]) == path);
    }
    ensure!(
        idle_ollama()? && TcpListener::bind(addr).is_ok(),
        "Local endpoint unavailable"
    );
    eprintln!("ATM9 QA verified portable environment for {addr}, reserve 3072 MiB");
    Ok(Some(addr))
}

pub(super) async fn released(addr: SocketAddrV4) -> Result<()> {
    for _ in 0..50 {
        if idle_ollama()? && TcpListener::bind(addr).is_ok() {
            eprintln!("ATM9 QA local endpoint released {addr}");
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    bail!("Ollama process or local binding still present after client exit")
}
