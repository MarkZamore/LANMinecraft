//! Portable save layout, profile handover, waypoints and transfer protocol.
//! Public entry points take the Minecraft directory beside LANMinecraft.exe.
mod manifest;
mod metadata;
mod model_reset;
mod nbt;
mod profiles;
pub mod saves;
mod storage;
mod transaction;
pub mod transfer;
pub mod waypoints;

use lm_steam::SteamId;
pub use manifest::validate_manifest;
pub use metadata::{WorldMetadata, read_metadata, rebind_build};
pub use profiles::{PlayerStorage, read_level_player_uuid};
pub use saves::{RemovalPlan, for_build};
use std::{
    fs, io,
    path::{Path, PathBuf},
    time::SystemTime,
};
use storage::*;

pub const SCHEMA_VERSION: u32 = lm_steam::protocol::PROTOCOL_VERSION;
pub const METADATA: &str = ".minecraft-portable-world.json";
pub const PLAYERS: &str = ".minecraft-portable-players.json";

#[derive(Clone, Debug)]
pub struct WorldContext {
    pub build_name: String,
    pub build_relative_path: String,
    pub pack_hash: String,
    pub minecraft_version: String,
    pub steam_id: SteamId,
    pub identity_name: String,
}
impl WorldContext {
    pub fn minecraft_uuid(&self) -> String {
        lm_steam::minecraft_uuid(self.steam_id)
    }
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorldEntry {
    pub name: String,
    pub path: PathBuf,
    pub relative_path: PathBuf,
    pub build_name: String,
    pub build_relative_path: String,
}
impl WorldEntry {
    pub fn display_name(&self) -> String {
        format!("{} ({})", self.name, self.build_name)
    }
}

/// Listing may learn an authenticated player's identity, never a pack assignment.
pub fn list_worlds(
    minecraft: &Path,
    context: Option<&WorldContext>,
) -> io::Result<Vec<WorldEntry>> {
    let root = minecraft.join("Worlds");
    let mut entries = Vec::new();
    for path in saves::display_paths(minecraft)? {
        // A parent might have been replaced since discovery. Do not read or
        // update identity through a reparse point, even for a visible row.
        if guard(minecraft, &path).is_err() || !matches!(saves::world(&path), Ok(true)) {
            continue;
        }
        let name = filename(&path)?.to_owned();
        let original = read_metadata(&path);
        let mut m = original
            .as_ref()
            .ok()
            .and_then(|v| v.clone())
            .unwrap_or_default();
        if original.is_ok()
            && let Some(context) = context
            && let Ok(_lock) = lock_closed(&path)
        {
            m.bind(context, false);
            if original.as_ref().ok().and_then(Option::as_ref) != Some(&m)
                && guard(minecraft, &path.join(METADATA)).is_ok()
                && matches!(saves::world(&path), Ok(true))
            {
                // Keep the row visible for readonly media too.
                let _ = json(&path.join(METADATA), &m);
            }
        }
        let build_name = if m.build_name.trim().is_empty() {
            "неизвестно".into()
        } else {
            m.build_name
        };
        let relative_path = path
            .strip_prefix(&root)
            .map_err(|_| invalid("Некорректный путь сохранения"))?
            .to_owned();
        entries.push(WorldEntry {
            name,
            path,
            relative_path,
            build_name,
            build_relative_path: m.build_relative_path,
        });
    }
    entries.sort_by(|a, b| saves::compare_names(&a.name, &b.name));
    Ok(entries)
}

pub fn recover(minecraft: &Path) -> io::Result<()> {
    transaction::recover(minecraft)?;
    transfer::recover(minecraft)
}

#[derive(Debug, Clone)]
pub struct WorldSession {
    model_reset_warnings: Vec<String>,
    minecraft: PathBuf,
    game_dir: PathBuf,
    context: WorldContext,
    started: SystemTime,
}
/// Identity preparation is limited to the selected pack. An explicit one-time
/// model reset also visits older worlds, each with its own journal and lock.
pub fn prepare_launch(
    minecraft: &Path,
    game_dir: &Path,
    context: &WorldContext,
) -> io::Result<WorldSession> {
    if context.minecraft_version.is_empty() {
        return Err(invalid("Не указана версия Minecraft"));
    }
    recover(minecraft)?;
    saves::prepare(minecraft, game_dir, &context.build_relative_path)?;
    let root = for_build(minecraft, &context.build_relative_path)?;
    let worlds = saves::direct_worlds(&root)?;
    profiles::prepare_all(minecraft, &worlds, context)?;
    let model_reset_warnings = model_reset::run(minecraft, &context.build_relative_path);
    if !model_reset_warnings.is_empty() {
        // A locked, newer or malformed world may be deferred. A failed
        // rollback in this process must stop the launch until recovery.
        transaction::ensure_reset_idle(minecraft)?;
    }
    waypoints::prepare(minecraft, game_dir, &worlds, context)?;
    Ok(WorldSession {
        model_reset_warnings,
        minecraft: minecraft.to_owned(),
        game_dir: game_dir.to_owned(),
        context: context.clone(),
        started: SystemTime::now(),
    })
}
impl WorldSession {
    pub fn model_reset_warnings(&self) -> &[String] {
        &self.model_reset_warnings
    }
    /// Call immediately before starting the JVM, after lengthy preparation if necessary.
    pub fn mark_started(&mut self) {
        self.started = SystemTime::now()
    }
    /// Never infer ownership from whichever account happens to be active at exit.
    pub fn stamp_closed(&self) -> io::Result<Vec<String>> {
        let ctx = &self.context;
        let dest = for_build(&self.minecraft, &ctx.build_relative_path)?;
        saves::adopt(&dest, &self.game_dir)?;
        let mut stamped = Vec::new();
        for world in saves::direct_worlds(&dest)? {
            let Some(lock_time) = checked(&world.join("session.lock"))? else {
                continue;
            };
            if lock_time.modified()? < self.started {
                continue;
            }
            let _guard = lock_closed(&world)?;
            let mut m = read_metadata(&world)?.unwrap_or_default();
            if !saves::belongs(&m.build_relative_path, &ctx.build_relative_path) {
                continue;
            }
            if m.build_relative_path.trim().is_empty() {
                m.build_relative_path = ctx.build_relative_path.clone();
                m.build_name = ctx.build_name.clone();
                if m.pack_hash.is_empty() {
                    m.pack_hash = ctx.pack_hash.clone()
                }
                stamped.push(filename(&world)?.to_owned())
            }
            m.bind(ctx, false);
            m.record_platform(&ctx.minecraft_version)?;
            if m.player_storage == PlayerStorage::Legacy.name() {
                m.legacy_host_steam_id64 = ctx.steam_id.to_string()
            }
            json(&world.join(METADATA), &m)?;
            waypoints::flush(&self.minecraft, &self.game_dir, &world, ctx)?;
        }
        saves::cleanup_placeholders(&self.minecraft)?;
        Ok(stamped)
    }
}
pub fn is_open(world: &Path) -> bool {
    lock_closed(world).is_err()
}

#[cfg(test)]
mod tests;

/// Select a locked save only after the game reported that LAN is open.
/// A file access denial alone must never be considered consent to host.
pub fn hosted_world(minecraft: &Path, build: &str) -> Option<PathBuf> {
    let dir = for_build(minecraft, build).ok()?;
    saves::direct_worlds(&dir)
        .ok()?
        .into_iter()
        .filter(|world| {
            checked(&world.join("session.lock")).is_ok_and(|m| m.is_some_and(|m| m.is_file()))
                && is_open(world)
                && read_metadata(world)
                    .is_ok_and(|m| m.is_none_or(|m| saves::belongs(&m.build_relative_path, build)))
        })
        .max_by_key(|world| {
            fs::metadata(world.join("level.dat"))
                .and_then(|m| m.modified())
                .ok()
        })
}
