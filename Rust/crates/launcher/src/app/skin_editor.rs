//! A pack opts into the editor contract. Only the game started for this
//! Steam account gets the fresh inbox. Never write into a user's source PNG.
use super::*;
use ring::rand::{SecureRandom, SystemRandom};
use std::{
    fs::{File, OpenOptions},
    io::{Cursor, Read},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
};

const MAX: u64 = 8 * 1024 * 1024;

pub(super) struct Session {
    mc: PathBuf,
    directory: PathBuf,
    owner: lm_steam::SteamId,
    last_error: Option<String>,
}

fn regular(path: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
        "Ожидался обычный файл скина"
    );
    Ok(file)
}

fn validate(bytes: &[u8]) -> Result<()> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_limits(png::Limits {
        bytes: MAX as usize,
    });
    let mut reader = decoder.read_info()?;
    let info = reader.info();
    ensure!(
        info.width == 64 && matches!(info.height, 32 | 64) && info.animation_control.is_none(),
        "Нужен статический скин PNG 64×64 или 64×32"
    );
    let mut pixels = vec![0; reader.output_buffer_size().context("Размер скина")?];
    reader.next_frame(&mut pixels)?;
    reader.finish()?;
    Ok(())
}

impl Session {
    pub(super) fn for_pack(
        mc: &Path,
        pack: &Path,
        owner: lm_steam::SteamId,
    ) -> Result<Option<Self>> {
        let flag = safe_join(pack, Path::new("launcher/skin-editor.txt"))?;
        if !flag.try_exists()?
            || regular(&flag)?.metadata()?.len() > 8
            || fs::read_to_string(&flag)?.trim() != "1"
        {
            return Ok(None);
        }
        let mut token = [0u8; 16];
        SystemRandom::new()
            .fill(&mut token)
            .map_err(|_| anyhow::anyhow!("Не удалось открыть канал скина"))?;
        let name = format!("Personal/Temp/skin-{:032x}", u128::from_le_bytes(token));
        let directory = safe_join(mc, Path::new(&name))?;
        let _parents = lm_io::guard_parents(&directory)?;
        fs::create_dir(&directory)?;
        Ok(Some(Self {
            mc: mc.into(),
            directory,
            owner,
            last_error: None,
        }))
    }

    pub(super) fn argument(&self) -> String {
        format!("-Dlanminecraft.skin.export={}", self.directory.display())
    }

    fn poll(&self, app: &mut Controller) -> Result<()> {
        let source = self.directory.join("skin.png");
        let _guards = lm_io::guard_existing_parents(&self.mc, &source)?;
        if !source.try_exists()? {
            return Ok(());
        }
        let mut file = regular(&source)?;
        ensure!(file.metadata()?.len() <= MAX, "Скин больше 8 МБ");
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        use std::fmt::Write as _;
        let mut hash = String::with_capacity(64);
        for v in ring::digest::digest(&ring::digest::SHA256, &bytes).as_ref() {
            write!(hash, "{v:02X}")?;
        }
        let destination = safe_join(
            &self.mc,
            &Path::new("Personal/Skins").join(format!("{hash}.png")),
        )?;
        let ack = safe_join(&self.directory, Path::new("accepted.sha256"))?;
        if ack.try_exists()?
            && regular(&ack)?.metadata()?.len() == 64
            && fs::read(&ack)? == hash.as_bytes()
        {
            return Ok(());
        }
        validate(&bytes)?;
        let _target_guards = lm_io::guard_parents(&destination)?;
        if !destination.try_exists()? {
            write_atomic(&destination, &bytes)?;
        }
        let _hold = regular(&destination)?;
        ensure!(
            lm_steam::inspect_skin(&destination)?.sha256 == hash,
            "Сохранённый файл скина изменён"
        );
        app.select_skin(&destination)?;
        app.changed = true;
        // The producer replaces skin.png atomically. Release the input
        // handle only after publishing the receipt for these exact bytes.
        write_atomic(&ack, hash.as_bytes())?;
        drop(file);
        Ok(())
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // Do not follow links or recursively delete third-party files.
        for name in ["skin.png", "accepted.sha256"] {
            let path = self.directory.join(name);
            if let Ok(_guards) = lm_io::guard_existing_parents(&self.mc, &path) {
                let _ = fs::remove_file(path);
            }
        }
        if let Ok(_guards) = lm_io::guard_existing_parents(&self.mc, &self.directory) {
            let _ = fs::remove_dir(&self.directory);
        }
    }
}

impl Controller {
    pub(super) fn select_skin(&mut self, path: &Path) -> Result<()> {
        ensure!(path.is_absolute(), "Не выбран файл скина");
        lm_steam::inspect_skin(path)?;
        self.settings.set_skin_source(&self.mc, path)?;
        if let Some(s) = &self.service {
            s.skin(Some(path))?;
        }
        self.model.skin_hint = skin_hint(&self.game_version).into();
        Ok(())
    }
    pub(super) fn poll_skin_editor(&mut self) {
        let Some(mut editor) = self.skin_editor.take() else {
            return;
        };
        if self.account.as_ref().map(|a| a.id) == Some(editor.owner) {
            let error = editor.poll(self).err().map(|e| format!("{e:#}"));
            if error != editor.last_error {
                if let Some(message) = &error {
                    log(&self.mc, &format!("Импорт скина: {message}"));
                }
                editor.last_error = error;
            }
        }
        self.skin_editor = Some(editor);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::Profile;

    fn png(width: u32, height: u32) -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(&vec![0x80; (width * height * 4) as usize])?;
        writer.finish()?;
        Ok(bytes)
    }

    #[test]
    fn editor_requires_complete_static_skin() -> Result<()> {
        validate(&png(64, 32)?)?;
        let mut data = png(64, 64)?;
        validate(&data)?;
        assert!(validate(&png(65, 64)?).is_err());
        assert!(validate(&png(64, 16)?).is_err());
        data.truncate(data.len() - 18);
        assert!(validate(&data).is_err());
        Ok(())
    }

    #[tokio::test]
    async fn skin_editor_is_opt_in_and_owned_by_one_game_account() -> Result<()> {
        let profile = Profile::create("Скин из игры")?;
        let (mut app, _queue) = load_controller(
            &profile.0,
            &profile.0,
            &profile.0.join("background.png"),
            false,
            false,
            crate::startup::StartupTrace::begin(),
        )?;
        let id = lm_steam::SteamId::new(76_561_197_960_265_729).unwrap();
        let pack = app.mc.join("Packs/Мой клиент");
        assert!(Session::for_pack(&app.mc, &pack, id)?.is_none());
        write_atomic(&pack.join("launcher/skin-editor.txt"), b"1\n")?;
        let editor = Session::for_pack(&app.mc, &pack, id)?.unwrap();
        let directory = editor.directory.clone();
        assert!(editor.argument().ends_with(directory.to_str().unwrap()));
        assert_ne!(
            directory,
            Session::for_pack(&app.mc, &pack, id)?.unwrap().directory
        );
        let original = profile.0.join("original.png");
        let first = png(64, 32)?;
        write_atomic(&original, &first)?;
        app.select_skin(&original)?;
        app.skin_editor = Some(editor);
        let export = directory.join("skin.png");
        let ack = directory.join("accepted.sha256");
        let second = match std::env::var_os("LANMINECRAFT_TEST_SKIN") {
            Some(path) => fs::read(path)?,
            None => png(64, 64)?,
        };
        write_atomic(&export, &second)?;
        app.poll_skin_editor();
        assert!(!ack.exists());
        app.account = Some(Account::new(id, "Test".to_owned()));
        app.poll_skin_editor();
        let saved = Settings::open(&app.mc)?.skin_source(&app.mc);
        assert!(saved.starts_with(app.mc.join("Personal/Skins")));
        assert_eq!(fs::read(&saved)?, second);
        assert_eq!(fs::read(&original)?, first);
        assert_eq!(
            fs::read_to_string(&ack)?,
            lm_steam::inspect_skin(&saved)?.sha256
        );
        let modified = fs::metadata(&ack)?.modified()?;
        app.poll_skin_editor();
        assert_eq!(fs::metadata(&ack)?.modified()?, modified);
        fs::remove_file(&ack)?;
        write_atomic(&export, &second[..24])?;
        app.poll_skin_editor();
        assert!(!ack.exists());
        assert_eq!(app.settings.skin_source(&app.mc), saved);
        write_atomic(&export, &first)?;
        let settings = app.mc.join("Personal/settings.json");
        let before = fs::read(&settings)?;
        write_atomic(&settings, b"{}")?;
        app.poll_skin_editor();
        assert!(!ack.exists());
        assert_eq!(fs::read(&settings)?, b"{}");
        assert_eq!(app.settings.skin_source(&app.mc), saved);
        write_atomic(&settings, &before)?;
        app.poll_skin_editor();
        assert_eq!(fs::read(app.settings.skin_source(&app.mc))?, first);
        app.skin_editor = None;
        assert!(!directory.exists());
        Ok(())
    }
}
