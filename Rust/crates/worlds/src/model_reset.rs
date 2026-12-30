//! 558 PlayerModelResetService. The pack provides a one-shot token. Its model
//! choice lives in existing player NBT, not in the mod's configuration files.
use super::*;
use crate::{
    nbt::{Compound, Nbt, Tag},
    transaction::Tx,
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs::{File, OpenOptions};

pub(super) const OPERATION: &str = "Reset player models";
const MARKER: &str = ".player-model-reset";
const ATTACHMENTS: &str = "neoforge:attachments";
const MODEL: &str = "yes_steve_model:model_id";
const MAX_NBT: u64 = 256 << 20;

fn digest(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

#[cfg(windows)]
fn single_file(file: &File) -> io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: file remains open, info is a writable Win32 output structure.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let meta = file.metadata()?;
    if info.nNumberOfLinks != 1
        || !meta.is_file()
        || is_link(&meta)
        || meta.permissions().readonly()
    {
        return Err(invalid("Файл мира защищён или имеет несколько имён"));
    }
    Ok(())
}
#[cfg(not(windows))]
fn single_file(file: &File) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    if file.metadata()?.nlink() != 1 {
        return Err(invalid("Файл мира имеет несколько имён"));
    }
    Ok(())
}

/// Pin the save directory and its playerdata subdirectory until commit or
/// rollback. A missing session.lock is reserved, never treated as a lease.
pub(super) fn lease(root: &Path, world: &Path) -> io::Result<Vec<File>> {
    guard(root, world)?;
    let mut handles = Vec::new();
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::*;
        for dir in world
            .ancestors()
            .take_while(|p| p.starts_with(root))
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .map(Path::to_owned)
            .chain(std::iter::once(checked_join(world, "playerdata")?))
        {
            if checked(&dir)?.is_none() && dir == world.join("playerdata") {
                continue;
            }
            let f = OpenOptions::new()
                .access_mode(0)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
                .open(dir)?;
            let m = f.metadata()?;
            if !m.is_dir() || is_link(&m) {
                return Err(invalid("Обнаружена ссылка вместо папки мира"));
            }
            handles.push(f);
        }
    }
    let path = checked_join(world, "session.lock")?;
    let mut opts = OpenOptions::new();
    opts.read(true).write(true);
    let missing = checked(&path)?.is_none();
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_DELETE_ON_CLOSE, FILE_FLAG_OPEN_REPARSE_POINT,
        };
        let flags = FILE_FLAG_OPEN_REPARSE_POINT
            | if missing {
                FILE_FLAG_DELETE_ON_CLOSE
            } else {
                0
            };
        opts.share_mode(0).create_new(missing).custom_flags(flags);
    }
    #[cfg(not(windows))]
    if missing {
        return Err(invalid("Нет блокировки мира"));
    }
    let file = opts.open(&path)?;
    single_file(&file)?;
    file.try_lock().map_err(io::Error::from)?;
    handles.push(file);
    Ok(handles)
}

fn reset(player: &mut Compound) -> io::Result<bool> {
    let model = player.ensure_group(ATTACHMENTS)?.ensure_group(MODEL)?;
    match model.get_unique("disabled")? {
        Some(Tag::Value(1, v)) if v == &[1] => return Ok(false),
        Some(Tag::Value(1, _)) | None => {}
        _ => return Err(invalid("Неизвестный флаг модели игрока")),
    }
    model.set("disabled", Tag::Value(1, vec![1]));
    let needs_default = match model.get_unique("model_id")? {
        Some(Tag::Value(8, v)) => v.len() <= 2 || &v[2..] == b"disabled",
        None => true,
        _ => return Err(invalid("Неизвестный формат модели игрока")),
    };
    if needs_default {
        if !matches!(
            model.get_unique("select_texture")?,
            None | Some(Tag::Value(8, _))
        ) {
            return Err(invalid("Неизвестный формат текстуры"));
        }
        let id = Tag::Value(8, b"\0\x07default".to_vec());
        model.set("model_id", id.clone());
        model.set("select_texture", id);
    }
    Ok(true)
}

fn writable(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    checked(path)?;
    single_file(&File::open(path)?)?;
    limited_read(path, limit)
}

fn edit(tx: &mut Tx<'_>, path: &Path, level: bool) -> io::Result<bool> {
    let before = writable(path, MAX_NBT)?;
    let mut nbt = Nbt::decode(&before)?;
    let player = if level {
        let Some(data) = nbt.root.group("Data")? else {
            return Err(invalid("Нет Data в level.dat"));
        };
        if data.group("Player")?.is_none() {
            return Ok(false);
        }
        nbt.root.ensure_group("Data")?.ensure_group("Player")?
    } else {
        &mut nbt.root
    };
    if !reset(player)? {
        return Ok(false);
    }
    // Nbt::encode round-trips every tag before returning the new bytes.
    let bytes = nbt.encode()?;
    tx.replace_verified(path, Some(&before), &bytes)?;
    Ok(true)
}

fn text(bytes: &[u8]) -> io::Result<&str> {
    let s = std::str::from_utf8(bytes).map_err(|_| invalid("Повреждён токен сброса модели"))?;
    Ok(s.trim_start_matches('\u{feff}').trim())
}

/// Refresh just the affected digests. Rebuilding the manifest with the
/// launching account would silently change the owner of another build.
fn update_manifest(
    tx: &mut Tx<'_>,
    world: &Path,
    before: &[u8],
    mut data: Value,
    changed: &[PathBuf],
) -> io::Result<()> {
    let mut dirty = false;
    for player in data
        .get_mut("players")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        for file in player
            .get_mut("files")
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            let Some(rel) = file.get("path").and_then(Value::as_str) else {
                continue;
            };
            if let Some(path) = changed
                .iter()
                .find(|p| p.strip_prefix(world).is_ok_and(|r| r == Path::new(rel)))
            {
                file["size"] = fs::metadata(path)?.len().into();
                file["sha256"] = hash(path)?.into();
                dirty = true;
            }
        }
    }
    if dirty {
        tx.replace_verified(
            &world.join(PLAYERS),
            Some(before),
            &serde_json::to_vec_pretty(&data)?,
        )?;
        manifest::validate_manifest(world)?;
    }
    Ok(())
}

fn apply(root: &Path, world: &Path, token: &str) -> io::Result<()> {
    guard(root, world)?;
    let marker = checked_join(world, MARKER)?;
    let old = checked(&marker)?
        .map(|_| writable(&marker, 1024))
        .transpose()?;
    if let Some(before) = old.as_deref() {
        let previous = text(before)?;
        if previous == token {
            return Ok(());
        }
        if previous.len() != 64 || !previous.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(invalid("Неизвестный формат отметки сброса модели"));
        }
    }
    let _lease = lease(root, world)?;
    profiles::resolve(world, None)?;
    let players = checked_join(world, PLAYERS)?;
    let manifest = if checked(&players)?.is_some() {
        let bytes = writable(&players, 32 << 20)?;
        let value: Value = serde_json::from_str(text(&bytes)?)?;
        if !value["schemaVersion"]
            .as_u64()
            .is_some_and(|v| (1..=u64::from(SCHEMA_VERSION)).contains(&v))
        {
            return Err(invalid("Неизвестная схема профилей игроков"));
        }
        manifest::validate_manifest(world)?;
        Some((bytes, value))
    } else {
        None
    };
    let mut tx = Tx::new(root, OPERATION)?;
    let mut changed = Vec::new();
    for path in children(&checked_join(world, "playerdata")?)? {
        if filename(&path)?.to_ascii_lowercase().ends_with(".dat")
            && checked(&path)?.is_some_and(|m| m.is_file())
            && edit(&mut tx, &path, false)?
        {
            changed.push(path);
        }
    }
    edit(&mut tx, &checked_join(world, "level.dat")?, true)?;
    if let Some((before, data)) = manifest
        && !changed.is_empty()
    {
        update_manifest(&mut tx, world, &before, data, &changed)?;
    }
    tx.replace_verified(&marker, old.as_deref(), format!("{token}\r\n").as_bytes())?;
    #[cfg(test)]
    crash_after_marker(root);
    tx.commit()
}

fn requested(root: &Path, build: &str) -> io::Result<Option<String>> {
    let token = checked_join(
        root,
        &format!("Packs/{build}/launcher/player-model-reset.txt"),
    )?;
    if checked(&token)?.is_none() {
        return Ok(None);
    }
    let bytes = limited_read(&token, 1 << 20)?;
    Ok(Some(digest(text(&bytes)?.as_bytes())))
}

pub(super) fn run(root: &Path, build: &str) -> Vec<String> {
    let token = match requested(root, build) {
        Ok(Some(s)) => s,
        Ok(None) => return vec![],
        Err(e) => return vec![format!("Сброс модели игрока отложен: {e}")],
    };
    let worlds = match saves::enumerate(root) {
        Ok(paths) => paths,
        Err(e) => {
            return vec![format!(
                "Не удалось перечислить миры для сброса модели: {e}"
            )];
        }
    };
    worlds
        .into_iter()
        .filter_map(|path| {
            apply(root, &path, &token)
                .err()
                .map(|e| format!("Сброс модели игрока в {} отложен: {e}", path.display()))
        })
        .collect()
}

#[cfg(test)]
fn crash_after_marker(root: &Path) {
    if std::env::var_os("LM_WORLD_RESET_CRASH").as_deref() == Some(root.as_os_str()) {
        std::process::exit(78);
    }
}
