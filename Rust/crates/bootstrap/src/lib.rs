//! Process entry points for the portable Windows launcher.
//! Run handle_command before acquiring the UI single-instance guard.
mod cache;
mod interactive;
mod native;
mod packet;
pub mod playtime;
mod transport;
pub mod update;
pub use cache::{Prepared, prepare};
pub use interactive::prepare_interactive;

#[derive(Debug, Clone, Copy)]
pub struct Progress {
    pub stage: &'static str,
    pub downloaded: u64,
    pub total: u64,
}

pub(crate) type Notify<'a> = dyn FnMut(Progress) -> bool + 'a;

#[derive(Debug)]
pub struct Cancelled;
impl std::fmt::Display for Cancelled {
    fn fmt(&self, fmt: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        fmt.write_str("Подготовка отменена")
    }
}
impl std::error::Error for Cancelled {}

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
