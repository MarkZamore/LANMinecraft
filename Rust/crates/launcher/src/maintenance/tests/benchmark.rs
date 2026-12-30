//! Run alone in release mode with --ignored --nocapture --test-threads=1.
use super::*;
use serde_json::json;
use windows_sys::Win32::{
    Foundation::FILETIME,
    System::{
        ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX},
        Threading::{GetCurrentProcess, GetProcessIoCounters, GetProcessTimes, IO_COUNTERS},
    },
};

fn counters() -> Result<(u64, IO_COUNTERS, PROCESS_MEMORY_COUNTERS_EX)> {
    let mut times = [FILETIME::default(); 4];
    let mut io = IO_COUNTERS::default();
    let mut mem = PROCESS_MEMORY_COUNTERS_EX {
        cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    // SAFETY: current process only. All output buffers are live and sized for the calls.
    unsafe {
        let p = GetCurrentProcess();
        ensure!(
            GetProcessTimes(
                p,
                &mut times[0],
                &mut times[1],
                &mut times[2],
                &mut times[3]
            ) != 0
        );
        ensure!(GetProcessIoCounters(p, &mut io) != 0);
        ensure!(K32GetProcessMemoryInfo(p, (&raw mut mem).cast(), mem.cb) != 0);
    }
    let ticks = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
    Ok((ticks(times[2]) + ticks(times[3]), io, mem))
}

#[test]
#[ignore = "isolated Windows cleanup benchmark"]
fn startup_cleanup_cost() -> Result<()> {
    let s = Stand::new();
    prestart(&s.mc)?;
    let lib = lm_packs::Library::new(s.mc.parent().unwrap())?;
    let catalog = lib.cached_catalog()?;
    let mut roots = Vec::new();
    let mut owned = Vec::new();
    let stamp = json!({"sizeBytes":1,"sha256":"2d711642b726b04401627ca9fbac32f5c8530fb1903cc4db02258717921a4881"});
    for entry in catalog.packs.iter().take(4) {
        let base = format!("Packs/{}", entry.relative_path);
        let mut source = serde_json::to_value(&entry.source)?;
        source["schemaVersion"] = json!(1);
        s.put(
            &format!("{base}/portable-pack-source.json"),
            &serde_json::to_vec(&source)?,
        );
        let desc =
            br#"{"schemaVersion":1,"minecraftVersion":"1.10.2","loader":{"type":"vanilla"}}"#;
        s.put(&format!("{base}/portable-pack.json"), desc);
        // The descriptor is locally edited. Cleanup must preserve owned
        // paths even when their current bytes differ from the receipt.
        let mut files = json!({"portable-pack.json":stamp});
        let root = under(&s.mc, &base)?;
        for i in 0..1800 {
            let rel = if i < 500 {
                format!("mods/mod-{i}.jar")
            } else {
                format!("config/group-{}/data/file-{i}.toml", i % 32)
            };
            let path = under(&root, &rel)?;
            fs::create_dir_all(path.parent().unwrap())?;
            fs::write(&path, b"x")?;
            owned.push(path);
            files[rel] = stamp.clone();
        }
        s.put(&format!("{base}/.portable-pack-sync.json"), &serde_json::to_vec(&json!({
            "schemaVersion":1, "revision":"benchmark", "files":files, "hasCompleteLauncherPaths":true
        }))?);
        roots.push(root);
    }
    ensure!(!roots.is_empty());
    for iteration in 0..=6 {
        for extra in [0, 100] {
            let mut obsolete = vec![];
            for root in &roots {
                for i in 0..extra {
                    let path = root.join(format!("mods/obsolete-{i}.jar"));
                    fs::write(&path, b"x")?;
                    obsolete.push(path);
                }
            }
            let mut last = 0;
            let (cpu, io, _) = counters()?;
            let start = Instant::now();
            let warnings = cleanup(&s.mc, &lib, &catalog, &s.stop, |p| {
                assert!(p > last);
                last = p;
            })?;
            let elapsed = start.elapsed();
            let (end, after, mem) = counters()?;
            ensure!(warnings.is_empty(), "{warnings:?}");
            ensure!(last == 100 && !s.mc.join(CHECKPOINT).try_exists()?);
            for path in &obsolete {
                ensure!(!path.try_exists()?);
            }
            for path in &owned {
                ensure!(fs::read(path)? == b"x");
            }
            println!(
                "SWEEP {}",
                json!({
                    "iteration":iteration, "owned":owned.len(), "deleted":obsolete.len(),
                    "ms":elapsed.as_secs_f64()*1000., "cpu_ms":(end-cpu) as f64/10000.,
                    "private":mem.PrivateUsage,"working_set":mem.WorkingSetSize,
                    "peak_ws":mem.PeakWorkingSetSize,
                    "reads":after.ReadOperationCount-io.ReadOperationCount,
                    "writes":after.WriteOperationCount-io.WriteOperationCount,
                    "other":after.OtherOperationCount-io.OtherOperationCount,
                    "read_bytes":after.ReadTransferCount-io.ReadTransferCount,
                    "written_bytes":after.WriteTransferCount-io.WriteTransferCount
                })
            );
        }
    }
    Ok(())
}
