//! QA host for Test-PlaytimeObserver.ps1 and real pinned bootstrap downloads.
//! Run only after copying the executable into an isolated project QA directory.
use anyhow::{Context, Result, ensure};

fn main() -> Result<()> {
    let exe = std::env::current_exe()?.canonicalize()?;
    let root = exe.parent().context("Missing root")?;
    ensure!(
        root.starts_with(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../../artifacts/agent-runs")
                .canonicalize()?
        ),
        "Use an isolated launcher fixture"
    );
    if let Some(code) = lm_bootstrap::handle_command() {
        std::process::exit(code)
    }
    let mut last = ("", 0);
    let mut network = false;
    let prepared = lm_bootstrap::prepare(root, |p| {
        if p.total != 0 {
            network = true
        }
        if last.0 != p.stage || p.downloaded == p.total || p.downloaded > last.1 + 1024 * 1024 {
            println!("{} {}/{}", p.stage, p.downloaded, p.total);
            last = (p.stage, p.downloaded);
        }
        true
    })?;
    println!(
        "network={network}, background={}, steam={}",
        prepared.background.display(),
        prepared.steam_dll.display()
    );
    ensure!(
        std::fs::OpenOptions::new()
            .write(true)
            .open(&prepared.steam_dll)
            .is_err(),
        "DLL not protected"
    );
    Ok(())
}
