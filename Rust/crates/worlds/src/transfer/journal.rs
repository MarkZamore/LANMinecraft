use crate::{storage::*, *};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

const BASE: &str = "Personal/Transfers";
const FILE: &str = "transaction.json";

/// Recovery in a second launcher must never dismantle an active handover.
pub(super) fn acquire(root: &Path) -> io::Result<fs::File> {
    let base = checked_join(root, BASE)?;
    fs::create_dir_all(&base)?;
    let file = fs::File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(checked_join(&base, "transfer.lock")?)?;
    file.try_lock()
        .map_err(|_| invalid("Передача мира уже выполняется"))?;
    Ok(file)
}
#[derive(Debug, Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Journal {
    schema_version: u32,
    pub transfer_id: String,
    role: String,
    pub state: String,
    pub source_world_path: PathBuf,
    pub escrow_path: PathBuf,
    pub installed_world_path: PathBuf,
    updated_at_utc: String,
}
impl Journal {
    /// Old C# journals only contain absolute paths. Rebase a sender only
    /// when the complete escrow suffix proves its original portable root.
    fn rebase(&mut self, root: &Path, dir: &Path) -> io::Result<()> {
        if self.role == "Sender" && !self.escrow_path.starts_with(dir) {
            let old = self
                .escrow_path
                .ancestors()
                .nth(5)
                .ok_or_else(|| invalid("Неизвестная структура журнала"))?;
            let name = filename(&self.source_world_path)?;
            if self.escrow_path
                != old
                    .join(BASE)
                    .join(&self.transfer_id)
                    .join("escrow")
                    .join(name)
            {
                return Err(invalid("Исходная папка мира не согласована с журналом"));
            }
            let relative = self
                .source_world_path
                .strip_prefix(old.join("Worlds"))
                .map_err(|_| invalid("Исходный мир записан вне Worlds"))?;
            self.escrow_path = dir.join("escrow").join(name);
            self.source_world_path = root.join("Worlds").join(relative);
        }
        if self.role == "Receiver"
            && !self.installed_world_path.as_os_str().is_empty()
            && !self.installed_world_path.starts_with(root)
        {
            let old = self
                .installed_world_path
                .ancestors()
                .skip(1)
                .take(2)
                .find(|p| {
                    p.file_name()
                        .is_some_and(|n| n.eq_ignore_ascii_case("Worlds"))
                })
                .ok_or_else(|| invalid("Неизвестная папка получателя"))?;
            self.installed_world_path = root.join("Worlds").join(
                self.installed_world_path
                    .strip_prefix(old)
                    .map_err(|_| invalid("Путь получателя"))?,
            );
        }
        self.validate(root, dir)
    }
    pub fn start(root: &Path, id: &str, source: Option<&Path>) -> io::Result<(Self, PathBuf)> {
        if !valid_id(id) {
            return Err(invalid("Некорректный номер передачи"));
        }
        let base = checked_join(root, BASE)?;
        fs::create_dir_all(&base)?;
        let dir = base.join(id);
        let mut j = Journal {
            schema_version: 1,
            transfer_id: id.into(),
            ..Default::default()
        };
        if let Some(source) = source {
            j.role = "Sender".into();
            j.source_world_path = source.to_owned();
            j.escrow_path = dir.join("escrow").join(filename(source)?);
            j.state = "Preparing".into();
        } else {
            j.role = "Receiver".into();
            j.state = "Receiving".into()
        }
        j.validate(root, &dir)?;
        fs::create_dir(&dir)?;
        j.updated_at_utc = now();
        json(&dir.join(FILE), &j)?;
        Ok((j, dir))
    }
    pub fn state(&mut self, dir: &Path, next: &str) -> io::Result<()> {
        let prev = std::mem::replace(&mut self.state, next.into());
        self.updated_at_utc = now();
        if let Err(e) = json(&dir.join(FILE), self) {
            self.state = prev;
            return Err(e);
        }
        Ok(())
    }
    fn validate(&self, root: &Path, dir: &Path) -> io::Result<()> {
        if self.schema_version != 1
            || !valid_id(&self.transfer_id)
            || !filename(dir)?.eq_ignore_ascii_case(&self.transfer_id)
            || dir.parent() != Some(checked_join(root, BASE)?.as_path())
        {
            return Err(invalid("Повреждён журнал передачи"));
        }
        guard(root, dir)?;
        let worlds = for_build(root, "")?;
        let check_world = |p: &Path| -> io::Result<()> {
            guard(&worlds, p)?;
            if !p
                .strip_prefix(&worlds)
                .is_ok_and(|r| (1..=2).contains(&r.components().count()))
            {
                return Err(invalid("Недопустимый путь мира в журнале"));
            }
            Ok(())
        };
        if self.role == "Sender" {
            check_world(&self.source_world_path)?;
            if self.escrow_path.parent() != Some(dir.join("escrow").as_path())
                || self.escrow_path.file_name() != self.source_world_path.file_name()
            {
                return Err(invalid("Несовпадение временного пути мира"));
            }
            guard(dir, &self.escrow_path)?;
        } else if self.role != "Receiver" {
            return Err(invalid("Неизвестная роль в журнале передачи"));
        }
        if !self.installed_world_path.as_os_str().is_empty() {
            check_world(&self.installed_world_path)?
        }
        Ok(())
    }
    pub fn install(
        &mut self,
        root: &Path,
        folder: &Path,
        name: &str,
        build: &str,
    ) -> io::Result<PathBuf> {
        if self.state != "Ready" || self.role != "Receiver" {
            return Err(invalid("Мир не готов к установке"));
        }
        let staging = checked_join(folder, "staging-world")?;
        let parent = for_build(root, build)?;
        if saves::world(&parent)? {
            return Err(invalid("Папка сборки занята миром"));
        }
        let mut name = name
            .trim()
            .chars()
            .map(|c| {
                if c < ' ' || r#"<>:"/\|?*"#.contains(c) {
                    '_'
                } else {
                    c
                }
            })
            .collect::<String>();
        name.truncate(name.trim_end_matches([' ', '.']).len());
        if !valid_leaf(&name) {
            name = "World".into()
        }
        let names = children(&parent)?
            .iter()
            .map(|p| filename(p).map(str::to_lowercase))
            .collect::<io::Result<std::collections::HashSet<_>>>()?;
        let mut next = name.clone();
        let mut suffix = 2;
        while names.contains(&next.to_lowercase()) {
            next = format!("{name} ({suffix})");
            suffix += 1
        }
        let destination = parent.join(next);
        self.installed_world_path = destination.clone();
        self.validate(root, folder)?;
        self.state(folder, "CommitReceived")?;
        fs::create_dir_all(&parent)?;
        self.validate(root, folder)?;
        rename_new(&staging, &destination)?;
        self.state(folder, "Installed")?;
        Ok(destination)
    }
    pub fn settle(&self, root: &Path, dir: &Path) -> io::Result<()> {
        self.validate(root, dir)?;
        match (self.role.as_str(), self.state.as_str()) {
            ("Sender", "CommitSent") => {
                if !self.escrow_path.is_dir() {
                    return Err(invalid("Нет копии неподтверждённого мира"));
                }
                let note = checked_join(dir, "escrow/ЧТО-ЭТО-ЗА-ПАПКА.txt")?;
                if !note.exists() {
                    atomic(&note,format!("\u{feff}Мир «{}» передавался другому игроку. Подтверждение не получено.\r\nУточните у друга, появился ли у него мир. Только если мир не дошёл, верните папку с миром в Minecraft\\Worlds.\r\n",filename(&self.source_world_path)?).as_bytes())?;
                }
                return Ok(());
            }
            ("Sender", "Preparing" | "Escrowed") => {
                if self.escrow_path.is_dir() {
                    let parent = self
                        .source_world_path
                        .parent()
                        .ok_or_else(|| invalid("Нет папки мира"))?;
                    fs::create_dir_all(parent)?;
                    rename_new(&self.escrow_path, &self.source_world_path)?;
                }
            }
            ("Sender", "Committed") | ("Receiver", "Receiving" | "Ready") => {}
            ("Receiver", "CommitReceived" | "Installed" | "Committed") => {
                if checked_join(dir, "staging-world")?.is_dir()
                    || self.installed_world_path.as_os_str().is_empty()
                    || !saves::world(&self.installed_world_path)?
                {
                    return Ok(());
                }
            }
            _ => return Err(invalid("Неизвестное состояние передачи")),
        }
        let escrow = checked_join(dir, "escrow")?;
        if escrow.exists()
            && (self.role == "Receiver"
                || children(&escrow)?.iter().any(|p| p != &self.escrow_path))
        {
            return Err(invalid("Неожиданная резервная копия в журнале передачи"));
        }
        remove_tree(root, dir)
    }
}
pub(super) fn valid_id(id: &str) -> bool {
    id.len() == 32 && Uuid::parse_str(id).is_ok()
}
pub(crate) fn recover(root: &Path) -> io::Result<()> {
    let base = checked_join(root, BASE)?;
    if !base.exists() {
        return Ok(());
    }
    let _lease = acquire(root)?;
    for d in children(&base)? {
        if !valid_id(filename(&d)?) || !checked(&d)?.is_some_and(|m| m.is_dir()) {
            continue;
        }
        let file = checked_join(&d, FILE)?;
        if !file.is_file() {
            if checked_join(&d, "escrow")?.exists() {
                return Err(invalid(format!(
                    "Для копии мира {} отсутствует журнал",
                    d.display()
                )));
            }
            if children(&d)?.is_empty() {
                fs::remove_dir(d)?
            }
            continue;
        }
        let mut j: Journal = read_json(&file)?;
        j.rebase(root, &d)?;
        j.settle(root, &d)?;
    }
    Ok(())
}
