//! Opt-in I06 QA. Never use an existing server, the user's environment or a
//! model reference from an untrusted source. The fixture owns every child.
use super::*;
use std::{
    io::{self, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE, WAIT_TIMEOUT},
    System::Threading::{
        CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessW,
        PROCESS_INFORMATION, ResumeThread, STARTUPINFOW, TerminateProcess, WaitForSingleObject,
    },
};

const MODEL: &str = "qwen3:1.7b";
const PIN: &str = "eaf055d2e0c88bf0acf96ca681eedc54524921365cef2b23f5e70e74305bba0b";
const INDEX: &str = "Лаунчер Rust/Minecraft/Launcher/Library/Launch/434654c9ebd7d922ae5a0520ffe82702f06a6830cafa49029867b32076d3f138.json";
const PACK: &str = "All the Mods 9 Modified";
fn profile_stamps() -> Result<Vec<Option<(u64, u64, u64)>>> {
    // Metadata only, no enumeration or reads of personal data.
    let profile = PathBuf::from(std::env::var_os("USERPROFILE").context("Profile")?);
    [
        ".ollama",
        ".ollama/id_ed25519",
        ".ollama/id_ed25519.pub",
        ".ollama/models",
        ".ollama/history",
        "AppData/Local/Ollama",
        "AppData/Local/Verity",
        "AppData/Roaming/Verity",
    ]
    .iter()
    .map(|path| match fs::symlink_metadata(profile.join(path)) {
        Ok(m) => Ok(Some((m.creation_time(), m.last_write_time(), m.len()))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    })
    .collect()
}

#[test]
#[ignore = "Explicit isolated local inference only"]
fn pinned_local_response() -> Result<()> {
    ensure!(std::env::var("LM_SERVE_PINNED_AI")? == "yes");
    let project = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .unwrap();
    let run = under(project, "artifacts/agent-runs/rust-migration")?;
    let base = under(&run, "ai-qa")?;
    ensure!(under(&base, "RUN.json")?.is_file() && under(&run, "RUN.json")?.is_file());
    ensure!(base == std::path::absolute(std::env::var("LM_PACK_QA_ROOT")?)?);
    let source = under(project, "Minecraft")?;
    ensure!(source == std::path::absolute(std::env::var("LM_PACK_AI_SOURCE")?)?);
    free_space(&base, 7 << 30)?;
    let wrapper: Value = load(&under(&run, INDEX)?, 16 << 20)?;
    let raw = wrapper["manifest"]
        .as_str()
        .context("Reference manifest")?
        .as_bytes();
    ensure!(sha(raw) == PIN);
    let manifest = Manifest::decode(raw)?;
    let stage = Stage::new(&base)?;
    let path = stage.0.clone();
    let library = Library::new(&path)?;
    let root = library.pack(PACK)?;
    let game = library.instance(PACK)?;
    let home = library.dir("Personal/Home")?;
    let mut inputs = Vec::new();
    let mut copy = |src: PathBuf, dst: PathBuf, size: u64, digest: &str| -> Result<()> {
        inputs.push((src.clone(), times(&fs::symlink_metadata(&src)?)));
        ensure!(
            verified_copy(&src, &dst, size, digest)?,
            "Pinned input mismatch"
        );
        Ok(())
    };
    let source_pack = under(&source, &format!("Packs/{PACK}"))?;
    for key in [
        LOCAL,
        CONTEXT,
        DESCRIPTOR,
        "launcher/ollama-recipe.json",
        "mods/verity-6.0.0-ru.1.jar",
    ] {
        let spec = manifest
            .files
            .iter()
            .find(|f| f.path == key)
            .context("Missing pin")?;
        copy(
            under(&source_pack, key)?,
            under(&root, key)?,
            spec.size_bytes,
            &spec.sha256,
        )?;
    }
    let plan = Plan::read(&library, &manifest.files, &root, None)?.context("No AI")?;
    ensure!(plan.requirements.model == MODEL && plan.pending()? == 2_960_751_580);
    for item in &plan.files {
        copy(
            safe_join(&source, item.path.strip_prefix(&library.minecraft)?)?,
            item.path.clone(),
            item.size,
            &item.sha,
        )?;
    }
    copy(
        safe_join(&source, plan.manifest.strip_prefix(&library.minecraft)?)?,
        plan.manifest.clone(),
        plan.bytes.len() as u64,
        &sha(&plan.bytes),
    )?;
    let jar = &plan.requirements.mod_path;
    fs::create_dir_all(game.join("mods"))?;
    fs::copy(under(&root, jar)?, under(&game, jar)?)?;
    let exe = under(&home, &format!("{}/current/ollama.exe", plan.install))?;
    let archive = plan.files[0].path.clone();
    let model = sha(&plan.bytes);
    let pack = PreparedPack {
        descriptor: Descriptor::from_dir(&root)?,
        pack_dir: root,
        instance_dir: game.clone(),
        hash: String::new(),
        revision: Some(manifest.revision),
        warning: None,
        source: None,
        ai: Some(plan),
        _lease: Arc::new(library.lease(PACK)?),
    };
    let vars = pack.prepare_ai(&home)?;
    let context: Value = load(
        &under(&game, "launcher-runtime/launch-context.json")?,
        65536,
    )?;
    ensure!(context["values"]["localAi.endpoint"] == format!("http://{}", vars["OLLAMA_HOST"]));
    ensure!(Path::new(&vars["OLLAMA_MODELS"]) == library.dir("Launcher/LocalAI/models")?);
    let bytes = walk(&path, |_| true)?
        .into_iter()
        .map(|p| Ok(under(&path, &p)?.metadata()?.len()))
        .collect::<Result<Vec<_>>>()?
        .iter()
        .sum::<u64>();
    ensure!(bytes < 11 * (1 << 29));
    ensure!(archive.starts_with(&path));
    fs::remove_file(archive)?;
    let _lock = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(&exe)?;
    println!(
        "I06 stage bytes={bytes}, model={model}, executable={}",
        hash_file(&exe)?
    );
    let before = profile_stamps()?;
    let start = Instant::now();
    let server = Server::spawn(&exe, &home, vars)?;
    while !server.check()? {
        ensure!(start.elapsed() < Duration::from_secs(40), "Startup timeout");
        thread::sleep(Duration::from_millis(100));
    }
    let version = server.request("/api/version", "")?;
    let tags = server.request("/api/tags", "")?;
    ensure!(
        tags["models"]
            .as_array()
            .is_some_and(|m| m.len() == 1 && m[0]["digest"] == model && m[0]["name"] == MODEL),
        "Wrong model"
    );
    println!(
        "I06 pid={} host={} version={} ready_ms={}",
        server.process.dwProcessId,
        server.address,
        version["version"],
        start.elapsed().as_millis()
    );
    let request = json!({"model": MODEL,"prompt":"Reply with exactly OK and nothing else.",
        "stream":false,"think":false,"keep_alive":0,
        "options":{"num_ctx":1024,"num_predict":10,"num_gpu":0,"num_thread":2,"temperature":0}});
    let result = server.request("/api/generate", &request.to_string())?;
    ensure!(
        result["model"] == MODEL
            && result["done"] == true
            && result["eval_count"].as_u64().is_some_and(|n| n > 0)
    );
    let answer = result["response"].as_str().context("No response")?.trim();
    ensure!(!answer.is_empty() && answer.len() <= 48 && answer.is_ascii());
    ensure!(server.check()?);
    println!(
        "I06 response={answer:?}, tokens={}, duration_ms={}",
        result["eval_count"],
        start.elapsed().as_millis()
    );
    drop(server);
    ensure!(
        before == profile_stamps()?,
        "Unexpected change to the host profile"
    );
    for (index, (file, state)) in inputs.iter().enumerate() {
        let current = times(&fs::symlink_metadata(file)?);
        ensure!(
            state.0 == current.0,
            "Input {index}: creation timestamp changed"
        );
        ensure!(
            state.1 == current.1,
            "Input {index}: write timestamp changed"
        );
        ensure!(state.3 == current.3, "Input {index}: length changed");
        ensure!(
            state.2 == current.2,
            "Input {index}: access timestamp changed"
        );
    }
    ensure!(
        pack.ai
            .as_ref()
            .unwrap()
            .files
            .iter()
            .skip(1)
            .all(|f| f.valid().unwrap_or(false))
    );
    println!(
        "I06 inputs={} profile=unchanged local_keys={}",
        inputs.len(),
        home.join(".ollama/id_ed25519").exists()
    );
    drop(_lock);
    drop(pack);
    drop(stage);
    ensure!(!path.try_exists()?, "Staging not clean");
    Ok(())
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateJobObjectW(attr: *const (), name: *const u16) -> HANDLE;
    fn AssignProcessToJobObject(job: HANDLE, process: HANDLE) -> i32;
    fn TerminateJobObject(job: HANDLE, code: u32) -> i32;
    fn SetInformationJobObject(job: HANDLE, class: i32, p: *const u64, size: u32) -> i32;
    fn QueryInformationJobObject(
        job: HANDLE,
        class: i32,
        p: *mut u32,
        size: u32,
        written: *mut u32,
    ) -> i32;
}
#[link(name = "iphlpapi")]
unsafe extern "system" {
    fn GetExtendedTcpTable(
        p: *mut u8,
        size: *mut u32,
        sorted: i32,
        family: u32,
        class: i32,
        reserved: u32,
    ) -> u32;
}
struct Server {
    job: HANDLE,
    process: PROCESS_INFORMATION,
    address: SocketAddr,
    proxy: TcpListener,
}
impl Drop for Server {
    fn drop(&mut self) {
        // SAFETY: the job has no name. Only the suspended child and its
        // descendants can be members. Failure before assignment owns just one child.
        unsafe {
            TerminateJobObject(self.job, 0);
            if !self.process.hProcess.is_null() {
                if WaitForSingleObject(self.process.hProcess, 1000) == WAIT_TIMEOUT {
                    TerminateProcess(self.process.hProcess, 1);
                    WaitForSingleObject(self.process.hProcess, 5000);
                }
                CloseHandle(self.process.hThread);
                CloseHandle(self.process.hProcess);
            }
            for _ in 0..100 {
                if self.members().is_ok_and(|p| p.is_empty()) {
                    break;
                }
                thread::sleep(Duration::from_millis(20));
            }
            CloseHandle(self.job);
        }
    }
}
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}
impl Server {
    fn spawn(exe: &Path, home: &Path, mut vars: BTreeMap<String, String>) -> Result<Self> {
        let address: SocketAddr = vars["OLLAMA_HOST"].parse()?;
        ensure!(
            address.ip() == std::net::Ipv4Addr::LOCALHOST && !matches!(address.port(), 0 | 11434)
        );
        ensure!(
            vars.len() == 5
                && vars["OLLAMA_NO_CLOUD"] == "true"
                && vars["OLLAMA_NUM_PARALLEL"] == "1"
                && vars["OLLAMA_MAX_LOADED_MODELS"] == "1"
        );
        let proxy = TcpListener::bind(("127.0.0.1", 0))?;
        proxy.set_nonblocking(true)?;
        let proxy_addr = format!("http://{}", proxy.local_addr()?);
        let os = std::env::var("SystemRoot")?;
        let work = exe.parent().unwrap();
        for (key, path) in [
            ("USERPROFILE", ""),
            ("HOME", ""),
            ("LOCALAPPDATA", "AppData/Local"),
            ("APPDATA", "AppData/Roaming"),
            ("TEMP", "Temp"),
            ("TMP", "Temp"),
            ("PROGRAMDATA", "ProgramData"),
            ("PUBLIC", "Public"),
            ("ALLUSERSPROFILE", "ProgramData"),
        ] {
            let value = if path.is_empty() {
                home.to_owned()
            } else {
                under(home, path)?
            };
            fs::create_dir_all(&value)?;
            vars.insert(key.into(), value.display().to_string());
        }
        vars.insert(
            "PATH".into(),
            format!("{};{os}\\System32;{os}", work.display()),
        );
        for (k, v) in [
            ("SYSTEMROOT", os.as_str()),
            ("WINDIR", &os),
            ("HTTP_PROXY", &proxy_addr),
            ("HTTPS_PROXY", &proxy_addr),
            ("ALL_PROXY", &proxy_addr),
            ("NO_PROXY", "127.0.0.1,localhost"),
            ("CUDA_VISIBLE_DEVICES", "-1"),
            ("ROCR_VISIBLE_DEVICES", "-1"),
            ("OLLAMA_VULKAN", "false"),
            ("OLLAMA_NOPRUNE", "true"),
            ("OLLAMA_NOHISTORY", "true"),
            ("OLLAMA_KEEP_ALIVE", "0"),
        ] {
            vars.insert(k.into(), v.into());
        }
        let mut block = Vec::new();
        for (k, v) in vars {
            block.extend(wide(&format!("{k}={v}")));
        }
        block.push(0);
        let ptr = std::ptr::null();
        // SAFETY: all UTF-16 buffers remain alive through process creation.
        // The server starts suspended and cannot create a runner outside our job.
        unsafe {
            let job = CreateJobObjectW(ptr, std::ptr::null());
            ensure!(!job.is_null(), "{}", io::Error::last_os_error());
            let mut server = Self {
                job,
                process: PROCESS_INFORMATION::default(),
                address,
                proxy,
            };
            // x64 JOBOBJECT_EXTENDED_LIMIT_INFORMATION is 144 bytes. LimitFlags
            // at byte offset 16 carries JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE.
            let mut limits = [0u64; 18];
            limits[2] = 0x2000;
            ensure!(
                SetInformationJobObject(job, 9, limits.as_ptr(), 144) != 0,
                "{}",
                io::Error::last_os_error()
            );
            let startup = STARTUPINFOW {
                cb: std::mem::size_of::<STARTUPINFOW>() as u32,
                ..Default::default()
            };
            let mut cmd = wide(&format!("\"{}\" serve", exe.display()));
            ensure!(
                CreateProcessW(
                    wide(&exe.to_string_lossy()).as_ptr(),
                    cmd.as_mut_ptr(),
                    std::ptr::null(),
                    std::ptr::null(),
                    0,
                    CREATE_SUSPENDED | CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT,
                    block.as_ptr().cast(),
                    wide(&work.to_string_lossy()).as_ptr(),
                    &startup,
                    &mut server.process
                ) != 0,
                "Launch: {}",
                io::Error::last_os_error()
            );
            ensure!(
                AssignProcessToJobObject(job, server.process.hProcess) != 0,
                "Job: {}",
                io::Error::last_os_error()
            );
            ensure!(ResumeThread(server.process.hThread) != u32::MAX);
            Ok(server)
        }
    }
    fn members(&self) -> Result<Vec<u32>> {
        // JobObjectBasicProcessIdList has two DWORDs followed by ULONG_PTRs.
        let mut data = [0u64; 65];
        // SAFETY: the query is synchronous and the output is pointer-aligned.
        ensure!(
            unsafe {
                QueryInformationJobObject(
                    self.job,
                    3,
                    data.as_mut_ptr().cast(),
                    520,
                    std::ptr::null_mut(),
                )
            } != 0
        );
        let n = (data[0] >> 32) as usize;
        ensure!(n <= 64);
        Ok(data[1..1 + n].iter().map(|v| *v as u32).collect())
    }
    fn check(&self) -> Result<bool> {
        let members = self.members()?;
        ensure!(
            members.contains(&self.process.dwProcessId),
            "The isolated server exited"
        );
        ensure!(
            self.proxy
                .accept()
                .is_err_and(|e| e.kind() == io::ErrorKind::WouldBlock),
            "Unexpected proxy connection"
        );
        let mut owns = false;
        for (family, stride, port, state, pid) in [(2u32, 24, 8, 0, 20), (23, 56, 20, 48, 52)] {
            let mut data = vec![0u32; 64 * 1024];
            let mut len = std::mem::size_of_val(data.as_slice()) as u32;
            // SAFETY: GetExtendedTcpTable writes at most len bytes of aligned
            // OWNER_PID_ALL data. Only rows owned by our job are inspected.
            let rc =
                unsafe { GetExtendedTcpTable(data.as_mut_ptr().cast(), &mut len, 0, family, 5, 0) };
            ensure!(rc == 0, "TCP inspection {rc}");
            let rows = data[0] as usize;
            ensure!(rows * stride + 4 <= len as usize);
            for entry in data[1..].chunks_exact(stride / 4).take(rows) {
                let owner = entry[pid / 4];
                if !members.contains(&owner) {
                    continue;
                }
                let ipv4 = family == 2;
                let local = |i: usize| {
                    if ipv4 {
                        entry[i].to_ne_bytes() == [127, 0, 0, 1]
                    } else {
                        entry[i..i + 3] == [0, 0, 0] && entry[i + 3].to_ne_bytes() == [0, 0, 0, 1]
                    }
                };
                ensure!(local(if ipv4 { 1 } else { 0 }), "Non-loopback socket");
                if entry[state / 4] == 2 {
                    if owner == self.process.dwProcessId
                        && u16::from_be(entry[port / 4] as u16) == self.address.port()
                    {
                        owns = true;
                    }
                } else {
                    ensure!(local(if ipv4 { 3 } else { 6 }), "Non-loopback peer");
                }
            }
        }
        Ok(owns)
    }
    fn request(&self, route: &str, body: &str) -> Result<Value> {
        ensure!(self.check()?);
        let mut stream = TcpStream::connect_timeout(&self.address, Duration::from_secs(2))?;
        ensure!(self.check()?);
        stream.set_write_timeout(Some(Duration::from_secs(2)))?;
        stream.set_read_timeout(Some(Duration::from_millis(300)))?;
        let method = if body.is_empty() { "GET" } else { "POST" };
        write!(
            stream,
            "{method} {route} HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            self.address,
            body.len()
        )?;
        let mut answer = Vec::new();
        let start = Instant::now();
        loop {
            ensure!(
                start.elapsed() < Duration::from_secs(120)
                    && answer.len() < 65536
                    && self.check()?
            );
            let mut buf = [0u8; 8192];
            match stream.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => answer.extend_from_slice(&buf[..n]),
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    continue;
                }
                Err(e) => return Err(e.into()),
            }
        }
        let text = std::str::from_utf8(&answer)?;
        let (headers, content) = text.split_once("\r\n\r\n").context("Empty HTTP response")?;
        ensure!(
            headers.starts_with("HTTP/1.1 200"),
            "Ollama endpoint {route} refused the request"
        );
        Ok(serde_json::from_str(content)?)
    }
}
