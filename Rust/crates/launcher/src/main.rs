#![windows_subsystem = "windows"]
#[cfg(feature = "desktop")]
mod app;
#[cfg(feature = "desktop")]
mod maintenance;
mod memory;
mod native;
#[cfg(feature = "desktop")]
mod online;
mod settings;

use anyhow::{Context, Result};
use std::{env, fs, path::Path};
const COMMIT: &str = env!("LAUNCHER_COMMIT");
const RELEASE: &str = env!("LAUNCHER_RELEASE");

fn main() {
    if let Some(code) = lm_bootstrap::handle_command() {
        std::process::exit(code)
    }
    if let Err(error) = start() {
        native::error(&format!("{error:#}"));
        std::process::exit(1)
    }
}
#[cfg(feature = "desktop")]
fn spike_args(mut args: impl Iterator<Item = std::ffi::OsString>) -> Option<Vec<String>> {
    args.find(|a| a.eq_ignore_ascii_case("--steam-spike"))?;
    Some(args.map(|a| a.to_string_lossy().into_owned()).collect())
}
fn start() -> Result<()> {
    let exe = env::current_exe()?;
    let root = exe.parent().context("Недоступен каталог лаунчера")?;
    #[cfg(feature = "desktop")]
    let spike = spike_args(env::args_os().skip(1));
    #[cfg(not(feature = "desktop"))]
    let spike = None::<Vec<String>>;
    let _instance = if spike.is_none() {
        let Some(guard) = native::SingleInstance::acquire()? else {
            return Ok(());
        };
        Some(guard)
    } else {
        None
    };
    let tmp = lm_io::safe_join(root, Path::new("Minecraft/Personal/Temp"))?;
    fs::create_dir_all(&tmp)?;
    for k in ["TEMP", "TMP"] {
        // SAFETY: no application threads have started. Only this process inherits the new paths.
        unsafe { env::set_var(k, &tmp) }
    }
    #[cfg(feature = "desktop")]
    if let Some(args) = spike {
        let Some(prepared) = lm_bootstrap::prepare_interactive(root)? else {
            std::process::exit(1223)
        };
        return Ok(lm_steam::spike::run(
            &prepared.steam_dll,
            &root.join("Minecraft/Personal"),
            &args,
        )?);
    }
    #[cfg(feature = "desktop")]
    let live = lm_runtime::live_sessions(&root.join("Minecraft"))?;
    #[cfg(feature = "desktop")]
    if lm_bootstrap::update::prestart(root, COMMIT, !live.is_empty())?
        == lm_bootstrap::update::Startup::Exit
    {
        return Ok(());
    }
    let Some(prepared) = lm_bootstrap::prepare_interactive(root)? else {
        std::process::exit(1223)
    };
    #[cfg(feature = "desktop")]
    return app::desktop(root, prepared, live);
    #[cfg(not(feature = "desktop"))]
    {
        let _ = (
            prepared,
            RELEASE,
            COMMIT,
            settings::Settings::open(&root.join("Minecraft"))?,
        );
        Ok(())
    }
}

#[cfg(all(test, feature = "desktop"))]
#[test]
fn diagnostic_switch_can_follow_other_arguments() {
    let parse = |v: &[&str]| spike_args(v.iter().map(std::ffi::OsString::from));
    assert_eq!(
        parse(&["--other", "--STEAM-Spike", "probe"]).unwrap(),
        ["probe"]
    );
    assert_eq!(parse(&["--steam-spike"]), Some(vec![]));
    assert_eq!(parse(&["--steam-spike-test"]), None);
}
