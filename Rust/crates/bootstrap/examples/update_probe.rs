//! Local staged-update fixture. Deliberately has no network mode.
use anyhow::{Context, Result, ensure};
use lm_bootstrap::update::{self, Startup};
use sha2::{Digest, Sha256};
use std::{env, fs, path::Path};

fn main() -> Result<()> {
    let exe = env::current_exe()?.canonicalize()?;
    let root = exe.parent().context("missing installation")?;
    ensure!(
        root.starts_with(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../../artifacts/agent-runs")
                .canonicalize()?
        ),
        "Use an isolated launcher fixture"
    );
    if let Some(code) = lm_bootstrap::handle_command() {
        std::process::exit(code)
    }
    let first = "a".repeat(40);
    let second = "b".repeat(40);
    let args: Vec<_> = env::args().skip(1).collect();
    let scenario = root.join("scenario.txt");
    if let Some(mode) = args.first()
        && mode.starts_with("setup-")
    {
        ensure!(
            matches!(
                mode.as_str(),
                "setup-install" | "setup-restart" | "setup-rollback"
            ),
            "bad scenario"
        );
        ensure!(!scenario.exists(), "Use a fresh installation");
        let mut bytes = fs::read(&exe)?;
        bytes.extend_from_slice(b"lm-test-new");
        let sha = format!("{:x}", Sha256::digest(&bytes));
        // Use the same release floor as Store::current, even in future CI runs.
        let next_release = env!("LAUNCHER_RELEASE").parse::<u32>()? + 1;
        let dir = root.join("Minecraft/Personal/Updates/Ready");
        ensure!(!dir.exists(), "Existing update");
        fs::create_dir_all(&dir)?;
        fs::write(dir.join("LANMinecraft.exe"), &bytes)?;
        fs::write(
            dir.join("update.json"),
            serde_json::to_vec(&update::Manifest {
                asset_name: "LANMinecraft.exe".into(),
                release_number: next_release,
                version: next_release.to_string(),
                published_at_utc: "2026-12-30T10:00:00Z".into(),
                schema_version: 2,
                commit_sha: second.clone(),
                sha256: sha,
                size_bytes: bytes.len() as u64,
            })?,
        )?;
        fs::write(&scenario, mode)?;
        ensure!(
            update::prestart(root, &first, true)? == Startup::WaitForGame,
            "Update ignored active game"
        );
        if mode == "setup-install" {
            update::install(root, &first, false)?;
        } else {
            ensure!(
                update::prestart(root, &first, false)? == Startup::Exit,
                "Did not schedule installation"
            );
        }
        return Ok(());
    }
    let mode = fs::read_to_string(&scenario)?;
    if matches!(mode.as_str(), "legacy-restart" | "legacy-crash") {
        ensure!(
            update::prestart(root, &second, false)? == Startup::Continue,
            "The 558 helper did not hand over a clean installation"
        );
        let ready = root.join("Minecraft/Personal/Updates");
        for name in [
            "Ready",
            "install-journal.json",
            "LANMinecraft.exe.bak",
            "rust-install.json",
        ] {
            ensure!(!ready.join(name).try_exists()?, "Unexpected state {name}");
        }
        if mode == "legacy-crash" {
            fs::write(root.join("result.txt"), "exited-before-confirm")?;
            std::process::exit(56);
        }
        // The old bootstrap has populated both caches. No network is
        // expected. A download notification cancels the probe immediately.
        let bundle = lm_bootstrap::prepare(root, |_| false)?;
        ensure!(bundle.background.is_file() && bundle.steam_dll.is_file());
        update::confirm(root)?;
        fs::write(root.join("result.txt"), "confirmed-558")?;
        return Ok(());
    }
    let target = fs::read(&exe)?.ends_with(b"lm-test-new");
    ensure!(
        update::prestart(root, if target { &second } else { &first }, false)? == Startup::Continue,
        "Unexpected startup mode"
    );
    if target && mode == "setup-rollback" {
        std::process::exit(56)
    }
    update::confirm(root)?;
    fs::write(
        root.join("result.txt"),
        if target { "confirmed" } else { "restored" },
    )?;
    Ok(())
}
