//! Process entry points for the portable Windows launcher.
//! Run handle_command before acquiring the UI single-instance guard.
mod cache;
mod native;
mod packet;
pub mod playtime;
pub mod update;
pub use cache::{Prepared, embedded_file, prepare};

#[derive(Debug, Clone, Copy)]
pub struct Progress {
    pub stage: &'static str,
    pub downloaded: u64,
    pub total: u64,
}

#[derive(Debug)]
pub struct Cancelled;
impl std::fmt::Display for Cancelled {
    fn fmt(&self, fmt: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        fmt.write_str("Подготовка отменена")
    }
}
impl std::error::Error for Cancelled {}

/// Use the same per-installation scratch directory in the UI, observer and
/// update helper. Only the helper knows the real root of a staged executable.
pub fn private_temp(root: &std::path::Path) -> anyhow::Result<()> {
    let _directory = native::Dir::root(root)?.personal()?.child("Temp")?;
    let temp = root.join("Minecraft/Personal/Temp");
    for key in ["TEMP", "TMP"] {
        // SAFETY: Windows permits set_var even after workers have started.
        // All callers use the same per-installation path for the process.
        unsafe { std::env::set_var(key, &temp) }
    }
    Ok(())
}

pub fn handle_command() -> Option<i32> {
    let mut args = std::env::args_os().skip(1);
    let command = args.next()?;
    let action = command.to_str()?;
    match action {
        "--track-playtime" | "--prune-playtime" => {
            let rest = args.map(|s| s.into_string()).collect::<Result<Vec<_>, _>>();
            Some(match rest {
                Ok(rest) => playtime::command(action, &rest).unwrap_or(13),
                Err(_) => 87,
            })
        }
        #[cfg(feature = "self-update")]
        "--apply-rust-update" if args.next().is_none() => Some(update::helper().unwrap_or(13)),
        _ => None,
    }
}
