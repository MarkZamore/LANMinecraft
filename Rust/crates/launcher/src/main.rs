#![windows_subsystem = "windows"]
#[cfg(feature = "desktop")]
mod app;
mod direct;
#[cfg(feature = "desktop")]
mod maintenance;
mod memory;
mod native;
#[cfg(feature = "desktop")]
mod net_adapters;
#[cfg(feature = "desktop")]
mod net_path;
#[cfg(feature = "desktop")]
mod net_probe;
#[cfg(feature = "desktop")]
mod net_setup;
#[cfg(feature = "desktop")]
mod online;
mod settings;
#[cfg(feature = "desktop")]
mod startup;

use anyhow::{Context, Result};
use std::env;
const COMMIT: &str = env!("LAUNCHER_COMMIT");
const RELEASE: &str = env!("LAUNCHER_RELEASE");

fn main() {
    if let Some(role) = direct::role(env::args_os().nth(1).as_deref()) {
        std::process::exit(direct::run(role));
    }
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
    #[cfg(feature = "desktop")]
    let mut trace = startup::StartupTrace::begin();
    #[cfg(feature = "desktop")]
    native::prepare_ui_imports()?;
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
    #[cfg(feature = "desktop")]
    if spike.is_none() && !root.join("Minecraft").try_exists()? {
        trace.mark("предстарт");
        return app::desktop(root, None, vec![], false, trace);
    }
    lm_bootstrap::private_temp(root)?;
    #[cfg(feature = "desktop")]
    if let Some(args) = spike {
        let prepared = lm_bootstrap::prepare(root, |_| true)?;
        return Ok(lm_steam::spike::run(
            &prepared.steam_dll,
            &root.join("Minecraft/Personal"),
            &args,
        )?);
    }
    #[cfg(feature = "desktop")]
    let live = lm_runtime::live_sessions(&root.join("Minecraft"))?;
    #[cfg(feature = "desktop")]
    let pending = match lm_bootstrap::update::prestart(root, COMMIT, !live.is_empty())? {
        lm_bootstrap::update::Startup::Exit => return Ok(()),
        lm_bootstrap::update::Startup::WaitForGame => true,
        lm_bootstrap::update::Startup::Continue => false,
    };
    #[cfg(feature = "desktop")]
    trace.mark("предстарт");
    let prepared = lm_bootstrap::prepare(root, |_| true)?;
    #[cfg(feature = "desktop")]
    return app::desktop(root, Some(prepared), live, pending, trace);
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
