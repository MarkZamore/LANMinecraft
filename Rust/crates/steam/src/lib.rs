//! Steam-backed identities, launcher-to-launcher protocol and Java handoff.
//! The SDK remains on its owner's thread. Game traffic belongs to e4steam.
mod client;
mod identity;
mod native;
pub mod notices;
mod online;
mod presence;
mod report_logs;
pub mod reports;
mod skin;
pub mod spike;
mod transport;
pub use client::SteamClient;
pub use native::verify_native;
pub use online::*;
pub use presence::*;
pub use skin::*;
pub use transport::{Incoming, PeerNetwork, PeerStream};
pub mod file;
pub mod protocol;

pub use identity::*;

use std::process::Command;

pub const APP_ID: u32 = 480;

/// Give Java its own overlay. The launcher process suppresses its overlay.
pub fn configure_jvm(command: &mut Command) {
    command
        .env("SteamAppId", "480")
        .env("SteamGameId", "480")
        .env_remove("SteamNoOverlayUIDrawing");
}

#[cfg(test)]
mod tests {
    use std::{fs, path::PathBuf, process::Command};

    /// Fresh synthetic input next to the test executable in the build stand.
    /// Only test-specific, predeclared names may be removed afterwards.
    pub(crate) struct Fixture(pub PathBuf, pub Vec<PathBuf>);
    impl Fixture {
        pub fn new() -> Self {
            let target = std::env::current_exe().unwrap();
            let path = target
                .parent()
                .unwrap()
                .join(format!("lm-steam-{}", uuid::Uuid::new_v4()));
            fs::create_dir(&path).unwrap();
            Self(path, Vec::new())
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            for file in &self.1 {
                let Ok(item) = lm_io::safe_join(&self.0, file) else {
                    continue;
                };
                if item.is_dir() {
                    let _ = fs::remove_dir(item);
                } else {
                    let _ = fs::remove_file(item);
                }
            }
            let _ = fs::remove_dir(&self.0);
        }
    }

    #[test]
    fn java_overlay_environment_is_local_to_the_command() {
        let mut command = Command::new("javaw");
        command.env("SteamNoOverlayUIDrawing", "1");
        super::configure_jvm(&mut command);
        let env = command
            .get_envs()
            .collect::<std::collections::HashMap<_, _>>();
        for key in ["SteamAppId", "SteamGameId"] {
            assert_eq!(env[std::ffi::OsStr::new(key)].unwrap(), "480");
        }
        assert_eq!(env[std::ffi::OsStr::new("SteamNoOverlayUIDrawing")], None);
    }
}
