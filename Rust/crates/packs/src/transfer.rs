//! PortableFormat v12. Personal payloads are built from pack defaults, never
//! from live player instances or submitted receipts.
use super::*;
use lm_steam::{
    PeerNetwork, PeerStream, SteamId,
    protocol::{PACK, PROTOCOL_VERSION, compatible, read_bounded, write_json},
};
use std::{
    io::{Seek, SeekFrom},
    time::Duration,
};
use zip::{ZipArchive, ZipWriter, write::SimpleFileOptions};

const META: &str = ".pack-transfer.json";
const MAX: u64 = 8u64 << 30;
const PAYLOAD: u64 = 16u64 << 30;
const META_LIMIT: u64 = 32 << 20;
const COUNT: usize = 100_000;

pub(super) fn private(path: &str) -> bool {
    let p = path.to_ascii_lowercase();
    service(top(&p))
        || p == "config/jei/world/server"
        || p.starts_with("config/jei/world/server/")
        || p.split('/').any(|seg| {
            seg.starts_with(".portable-")
                || seg.ends_with(".lock")
                || matches!(
                    seg,
                    "saves"
                        | "worlds"
                        | "playerdata"
                        | "logs"
                        | "screenshots"
                        | "crash-reports"
                        | "backups"
                        | "local"
                        | "xaero"
                        | "search_index"
                        | "launcher-runtime"
                        | ".git"
                        | "usercache.json"
                        | "usernamecache.json"
                        | "servers.dat"
                        | "servers.dat_old"
                        | "level.dat"
                        | "level.dat_old"
                        | "command_history.txt"
                        | "steam-identity.json"
                        | "uuid.json"
                        | "identity-profiles.properties"
                        | "skin-profiles.properties"
                )
        })
}
fn personal_root(name: &str) -> bool {
    matches!(
        name.to_lowercase().as_str(),
        "mods"
            | "config"
            | "defaultconfigs"
            | "kubejs"
            | "scripts"
            | "resourcepacks"
            | "shaderpacks"
            | "texturepacks"
            | "data"
            | "datapacks"
            | "patchouli_books"
            | "global_packs"
            | "globalpacks"
            | "resources"
            | "coremods"
            | "launcher"
    )
}
fn shareable(path: &str, managed: bool, client: &str) -> bool {
    if private(path) {
        return false;
    }
    if !path.contains('/') {
        return eq(path, DESCRIPTOR)
            || eq(path, "options.txt")
            || eq(path, client)
            || managed && !instance::private(path);
    }
    !instance::private(path) && (managed || personal_root(top(path)))
}
fn name(s: &str) -> Result<()> {
    folder(s)?;
    ensure!(!s.starts_with('.'));
    payload(s)
}
fn check_can_import(library: &Library, pack: &str) -> Result<()> {
    name(pack)?;
    let root = library.dir("Packs")?;
    ensure!(
        !ordinary(&root)? || root.is_dir(),
        "Папка сборок недоступна или является ссылкой."
    );
    Ok(())
}
fn report(progress: Reporter<'_>, message: &str, done: u64, total: u64) {
    progress(Progress {
        message: message.to_owned(),
        fraction: Some(done as f64 / total.max(1) as f64),
        downloaded: done,
        total,
    })
}
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Archive {
    schema_version: u32,
    pack_name: String,
    managed: bool,
    required_features: Vec<String>,
    client_jar: String,
    files: Vec<PackFile>,
}
impl Archive {
    fn validate(&self) -> Result<u64> {
        ensure!(compatible(self.schema_version) && self.files.len() <= COUNT);
        name(&self.pack_name)?;
        features(&self.required_features)?;
        ensure!(self.managed || self.required_features.is_empty());
        let mut paths = HashSet::new();
        let mut size = 0u64;
        for f in &self.files {
            f.validate()?;
            ensure!(
                shareable(&f.path, self.managed, &self.client_jar)
                    && paths.insert(f.path.to_uppercase()),
                "Запрещённый или повторный файл {}",
                f.path
            );
            size = size.saturating_add(f.size_bytes);
        }
        ensure!(
            size <= PAYLOAD
                && paths.contains(&DESCRIPTOR.to_uppercase())
                && (self.client_jar.is_empty() || paths.contains(&self.client_jar.to_uppercase()))
        );
        for file in &self.files {
            for (i, _) in file.path.match_indices('/') {
                ensure!(!paths.contains(&file.path[..i].to_uppercase()));
            }
        }
        Ok(size)
    }
    fn collect(root: &Path, pack: &str, cancel: &AtomicBool) -> Result<Self> {
        name(pack)?;
        ensure!(
            !under(root, PENDING)?.exists(),
            "Не завершено обновление сборки"
        );
        let d = Descriptor::from_dir(root)?;
        let client = d.client_jar.unwrap_or_default();
        let receipt = Receipt::read(root)?;
        let mut files = Vec::new();
        if let Some(r) = &receipt {
            r.verify(root, cancel)?;
            files.extend(r.files.iter().map(|(path, stamp)| stamp.file(path)));
        } else {
            for rel in walk(root, |s| personal_root(s) || shareable(s, false, &client))? {
                check(cancel)?;
                ensure!(files.len() < COUNT);
                if shareable(&rel, false, &client) {
                    files.push(Stamp::for_file(&under(root, &rel)?)?.file(&rel));
                }
            }
        }
        let data = Self {
            pack_name: pack.to_owned(),
            schema_version: PROTOCOL_VERSION,
            client_jar: client,
            files,
            managed: receipt.is_some(),
            required_features: receipt
                .and_then(|r| r.required_launcher_features)
                .unwrap_or_default(),
        };
        data.validate()?;
        Ok(data)
    }
    fn matches(&self, other: &Archive) -> bool {
        let set = |v: &[String]| v.iter().cloned().collect::<HashSet<_>>();
        let keys = |v: &[PackFile]| {
            v.iter()
                .map(|f| (f.path.to_uppercase(), f.size_bytes, f.sha256.to_lowercase()))
                .collect::<HashSet<_>>()
        };
        self.managed == other.managed
            && self.client_jar == other.client_jar
            && set(&self.required_features) == set(&other.required_features)
            && keys(&self.files) == keys(&other.files)
    }
}

pub fn export(
    library: &Library,
    catalog: &Catalog,
    path: &str,
    destination: &Path,
    cancel: &AtomicBool,
    progress: Reporter<'_>,
) -> Result<()> {
    let _guard = library.lease(path)?;
    library.stopped(path)?;
    ensure!(
        catalog.personal(path) && library.source(catalog, path)?.is_none(),
        "Для передачи выберите личную сборку."
    );
    let root = library.pack(path)?;
    let archive = Archive::collect(&root, path, cancel)?;
    let total = archive.validate()?;
    let mut done = 0;
    ensure!(!destination.exists() && !destination.starts_with(&root));
    let file = File::create_new(destination)?;
    let result = (|| {
        let mut zip = ZipWriter::new(file);
        let options =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        for f in &archive.files {
            check(cancel)?;
            zip.start_file(
                format!("pack/{}", f.path),
                options.large_file(f.size_bytes >= u32::MAX as u64),
            )?;
            let digest = copy_checked(
                File::open(under(&root, &f.path)?)?,
                &mut zip,
                f.size_bytes,
                cancel,
            )?;
            ensure!(
                eq(&digest, &f.sha256),
                "Состав сборки изменился во время передачи."
            );
            done += f.size_bytes;
            report(progress, "Упаковка сборки", done, total);
        }
        ensure!(archive.matches(&Archive::collect(&root, path, cancel)?));
        let meta = serde_json::to_vec(&archive)?;
        ensure!(meta.len() as u64 <= META_LIMIT);
        zip.start_file(META, options)?;
        zip.write_all(&meta)?;
        let out = zip.finish()?;
        out.sync_all()?;
        ensure!(out.metadata()?.len() <= MAX);
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(destination);
    }
    result
}
fn open(path: &Path) -> Result<(ZipArchive<File>, Archive)> {
    ensure!(ordinary(path)?);
    let mut file = File::open(path)?;
    let size = file.metadata()?.len();
    ensure!((22..=MAX).contains(&size));
    let mut footer = [0u8; 22];
    file.seek(SeekFrom::End(-22))?;
    file.read_exact(&mut footer)?;
    ensure!(footer.starts_with(b"PK\x05\x06"));
    let mut count = u16::from_le_bytes(footer[10..12].try_into()?) as u64;
    let mut dir = u32::from_le_bytes(footer[12..16].try_into()?) as u64;
    if count == 65535 || dir == u32::MAX as u64 || &footer[16..20] == b"\xff\xff\xff\xff" {
        let mut trailer = [0; 20];
        file.seek(SeekFrom::End(-42))?;
        file.read_exact(&mut trailer)?;
        ensure!(trailer.starts_with(b"PK\x06\x07"));
        let at = u64::from_le_bytes(trailer[8..16].try_into()?);
        let mut header = [0; 56];
        file.seek(SeekFrom::Start(at))?;
        file.read_exact(&mut header)?;
        ensure!(header.starts_with(b"PK\x06\x06"));
        count = u64::from_le_bytes(header[32..40].try_into()?);
        dir = u64::from_le_bytes(header[40..48].try_into()?);
    }
    ensure!(count <= COUNT as u64 + 1 && dir <= 64 << 20 && dir < size);
    file.rewind()?;
    let mut zip = ZipArchive::new(file)?;
    ensure!(zip.len() as u64 == count);
    let mut bytes = vec![];
    {
        let f = zip.by_name(META)?;
        ensure!(f.size() <= META_LIMIT && !f.is_symlink() && f.is_file());
        f.take(META_LIMIT + 1).read_to_end(&mut bytes)?;
        ensure!(bytes.len() as u64 <= META_LIMIT);
    }
    let manifest: Archive = parse(&bytes)?;
    manifest.validate()?;
    ensure!(zip.len() == manifest.files.len() + 1);
    for item in &manifest.files {
        let f = zip.by_name(&format!("pack/{}", item.path))?;
        ensure!(f.size() == item.size_bytes && f.is_file() && !f.is_symlink());
    }
    Ok((zip, manifest))
}
pub fn inspect(archive: &Path) -> Result<String> {
    Ok(open(archive)?.1.pack_name)
}
fn numbered(name: &str, index: usize) -> String {
    if index == 1 {
        return name.to_owned();
    }
    let suffix = format!(" ({index})");
    let mut result = name.to_owned();
    while result.encode_utf16().count() + suffix.len() > 120 {
        result.pop();
    }
    format!("{}{suffix}", result.trim_end_matches(['.', ' ']))
}
pub fn import(
    library: &Library,
    catalog: &Catalog,
    archive: &Path,
    expected: Option<&str>,
    cancel: &AtomicBool,
    progress: Reporter<'_>,
) -> Result<String> {
    let (mut zip, data) = open(archive)?;
    check_can_import(library, &data.pack_name)?;
    ensure!(
        expected.is_none_or(|s| s == data.pack_name),
        "Имя сборки не совпадает с предложением."
    );
    let total = data.validate()?;
    free_space(&library.minecraft, total)?;
    let stage = Stage::new(&library.dir("Personal/Temp")?)?;
    let mut receipt = Receipt {
        schema_version: 1,
        has_complete_launcher_paths: true,
        required_launcher_features: (!data.required_features.is_empty())
            .then(|| data.required_features.clone()),
        ..Default::default()
    };
    let mut done = 0;
    for f in &data.files {
        check(cancel)?;
        let dest = under(&stage.0, &f.path)?;
        fs::create_dir_all(dest.parent().unwrap())?;
        let entry = zip.by_name(&format!("pack/{}", f.path))?;
        let digest = copy_checked(entry, File::create_new(&dest)?, f.size_bytes, cancel)?;
        ensure!(eq(&digest, &f.sha256), "Повреждён файл {}", f.path);
        if data.managed {
            receipt
                .files
                .insert(f.path.clone(), Stamp::for_file(&dest)?);
        }
        done += f.size_bytes;
        report(progress, "Установка сборки", done, total);
    }
    ensure!(
        Descriptor::from_dir(&stage.0)?
            .client_jar
            .unwrap_or_default()
            == data.client_jar
    );
    if data.managed {
        save(&under(&stage.0, RECEIPT)?, &receipt)?;
    }
    fs::create_dir_all(library.dir("Packs")?)?;
    for i in 1..=1000 {
        check(cancel)?;
        let name = numbered(&data.pack_name, i);
        if catalog.known(&name) || !catalog.personal(&name) {
            continue;
        }
        let Ok(_guard) = library.lease(&name) else {
            continue;
        };
        if library.stopped(&name).is_err() {
            continue;
        }
        let dest = library.pack(&name)?;
        if dest.is_dir()
            && !under(&dest, MARKER)?.exists()
            && Archive::collect(&dest, &name, cancel).is_ok_and(|a| a.matches(&data))
        {
            return Ok(name);
        }
        if dest.exists()
            || library.instance(&name)?.exists()
            || lm_worlds::for_build(&library.minecraft, &name)?.exists()
            || !lm_worlds::RemovalPlan::for_build(&library.minecraft, &name)?
                .targets()
                .is_empty()
        {
            continue;
        }
        match fs::rename(&stage.0, &dest) {
            Ok(()) => return Ok(name),
            Err(_) if dest.exists() => continue,
            Err(e) => return Err(e.into()),
        }
    }
    bail!("Не удалось подобрать свободное имя для полученной сборки.")
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Header {
    protocol: String,
    protocol_version: u32,
    transfer_id: Uuid,
    pack_name: String,
    bytes: u64,
    sha256: String,
}
impl Header {
    fn parse(first: &[u8]) -> Result<Self> {
        ensure!(first.len() <= 4096);
        let h: Self = parse(first)?;
        name(&h.pack_name)?;
        ensure!(
            h.protocol == PACK
                && compatible(h.protocol_version)
                && !h.transfer_id.is_nil()
                && (1..=MAX).contains(&h.bytes)
                && valid_hex(&h.sha256)
        );
        Ok(h)
    }
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Reply {
    protocol: String,
    protocol_version: u32,
    transfer_id: Uuid,
    status: String,
}
fn reply(stream: &mut impl Write, id: Uuid, status: &str) -> Result<()> {
    write_json(
        stream,
        &Reply {
            protocol: PACK.into(),
            protocol_version: PROTOCOL_VERSION,
            transfer_id: id,
            status: status.into(),
        },
    )?;
    Ok(())
}
fn expect(stream: &mut impl Read, id: Uuid, status: &str) -> Result<()> {
    let r: Reply = parse(&read_bounded(stream, 4096)?)?;
    ensure!(r.protocol == PACK && compatible(r.protocol_version) && r.transfer_id == id);
    if r.status == status {
        return Ok(());
    }
    bail!(
        "{}",
        match r.status.as_str() {
            "Declined" => "Игрок отклонил передачу сборки.",
            "Busy" => "Получатель занят другой операцией.",
            "NoSpace" => "У получателя недостаточно места для архива сборки.",
            _ => "Передача сборки не подтверждена.",
        }
    )
}
fn pump(
    mut reader: impl Read,
    mut writer: impl Write,
    total: u64,
    cancel: &AtomicBool,
    progress: Reporter<'_>,
) -> Result<String> {
    let mut buffer = vec![0; 128 << 10];
    let mut done = 0;
    let mut digest = Sha256::new();
    while done < total {
        check(cancel)?;
        let size = (total - done).min(buffer.len() as u64) as usize;
        reader.read_exact(&mut buffer[..size])?;
        writer.write_all(&buffer[..size])?;
        digest.update(&buffer[..size]);
        done += size as u64;
        report(progress, "Передача сборки", done, total)
    }
    writer.flush()?;
    Ok(format!("{:x}", digest.finalize()))
}
pub fn busy(stream: &mut PeerStream, first: &[u8]) -> Result<()> {
    reply(stream, Header::parse(first)?.transfer_id, "Busy")
}
pub fn send(
    library: &Library,
    catalog: &Catalog,
    network: &PeerNetwork,
    peer: SteamId,
    path: &str,
    cancel: &AtomicBool,
    progress: Reporter<'_>,
) -> Result<()> {
    let tmp = Stage::new(&library.dir("Personal/Temp")?)?;
    let archive = under(&tmp.0, "send.lanpack")?;
    export(library, catalog, path, &archive, cancel, progress)?;
    let head = Header {
        protocol: PACK.into(),
        protocol_version: PROTOCOL_VERSION,
        transfer_id: Uuid::new_v4(),
        pack_name: path.into(),
        bytes: archive.metadata()?.len(),
        sha256: hash_file(&archive)?,
    };
    let mut stream = network.connect_file(peer)?;
    stream.set_read_timeout(Duration::from_secs(120));
    stream.set_write_timeout(Duration::from_secs(120));
    write_json(&mut stream, &head)?;
    expect(&mut stream, head.transfer_id, "Accepted")?;
    let digest = pump(
        File::open(archive)?,
        lm_steam::file::Body::new(&mut stream, true, head.bytes)?,
        head.bytes,
        cancel,
        progress,
    )?;
    ensure!(digest == head.sha256);
    reply(&mut stream, head.transfer_id, "Sent")?;
    stream.set_read_timeout(Duration::from_secs(1800));
    expect(&mut stream, head.transfer_id, "Stored")
}
pub fn accept_with_event(
    library: &Library,
    catalog: &Catalog,
    stream: &mut PeerStream,
    first: &[u8],
    events: (impl FnOnce(&str, u64) -> bool, impl FnOnce(String)),
    cancel: &AtomicBool,
    progress: Reporter<'_>,
) -> Result<()> {
    stream.set_read_timeout(Duration::from_secs(120));
    stream.set_write_timeout(Duration::from_secs(120));
    receive(library, catalog, stream, first, events, cancel, progress)
}

fn receive(
    library: &Library,
    catalog: &Catalog,
    stream: &mut impl lm_steam::file::FileIo,
    first: &[u8],
    (confirm, installed): (impl FnOnce(&str, u64) -> bool, impl FnOnce(String)),
    cancel: &AtomicBool,
    progress: Reporter<'_>,
) -> Result<()> {
    let h = Header::parse(first)?;
    if let Err(err) = check_can_import(library, &h.pack_name) {
        reply(stream, h.transfer_id, "Failed")?;
        return Err(err);
    }
    if let Err(err) = free_space(&library.minecraft, h.bytes) {
        reply(stream, h.transfer_id, "NoSpace")?;
        return Err(err);
    }
    if !confirm(&h.pack_name, h.bytes) {
        reply(stream, h.transfer_id, "Declined")?;
        bail!("Предложение отклонено.")
    }
    let stage = Stage::new(&library.dir("Personal/Temp")?)?;
    let archive = under(&stage.0, "receive.lanpack")?;
    let file = File::create_new(&archive)?;
    reply(stream, h.transfer_id, "Accepted")?;
    let received = (|| {
        let digest = pump(
            lm_steam::file::Body::new(stream, false, h.bytes)?,
            file,
            h.bytes,
            cancel,
            progress,
        )?;
        ensure!(eq(&digest, &h.sha256), "Архив повреждён.");
        expect(stream, h.transfer_id, "Sent")?;
        import(
            library,
            catalog,
            &archive,
            Some(&h.pack_name),
            cancel,
            progress,
        )
    })();
    match received {
        Ok(name) => {
            // The install is durable even when the last reply cannot reach the sender.
            installed(name);
            reply(stream, h.transfer_id, "Stored")
        }
        Err(error) => {
            let _ = reply(stream, h.transfer_id, "Failed");
            Err(error)
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::{
        cell::Cell,
        io::{Cursor, ErrorKind},
    };

    struct FakePeer<'a> {
        input: Cursor<Vec<u8>>,
        replies: Vec<u8>,
        installed: &'a Cell<bool>,
    }
    impl lm_steam::file::FileIo for FakePeer<'_> {}
    impl Read for FakePeer<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.input.read(buf)
        }
    }
    impl Write for FakePeer<'_> {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            if self.installed.get() {
                return Err(ErrorKind::BrokenPipe.into());
            }
            self.replies.write(buf)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    #[cfg(reference_qa)]
    #[test]
    fn invalid_packs_root_prevents_prompt_and_lost_ack_keeps_install() -> Result<()> {
        let dir = fs::canonicalize(std::env::var("LM_PACK_QA_ROOT")?)?;
        ensure!(dir.ends_with("artifacts/agent-runs/rust-migration/packs"));
        let catalog = Catalog::parse(&read(&dir.join("catalog.json"), LIMIT)?)?;
        let local = Stage::new(&dir)?;
        let library = Library::new(&local.0)?;
        let data = read(&dir.join("558.lanpack"), MAX)?;
        verify_lost_ack(&library, &catalog, data, "Hide and Hunt")
    }
    pub(crate) fn verify_lost_ack(
        library: &Library,
        catalog: &Catalog,
        mut data: Vec<u8>,
        offered: &str,
    ) -> Result<()> {
        let renamed = numbered(offered, 2);
        let id = Uuid::new_v4();
        let header = serde_json::to_vec(&Header {
            protocol: PACK.into(),
            protocol_version: PROTOCOL_VERSION,
            transfer_id: id,
            pack_name: offered.into(),
            bytes: data.len() as u64,
            sha256: sha(&data),
        })?;
        reply(&mut data, id, "Sent")?;
        let stored = Cell::new(false);
        let mut peer = FakePeer {
            input: Cursor::new(data),
            replies: Vec::new(),
            installed: &stored,
        };
        let cancel = AtomicBool::new(false);
        let dir = library.dir("Packs")?;
        fs::create_dir_all(dir.parent().unwrap())?;
        fs::write(&dir, b"not a directory")?;
        assert!(
            receive(
                library,
                catalog,
                &mut peer,
                &header,
                (
                    |_: &str, _| panic!("Unexpected prompt"),
                    |_| panic!("Unexpected callback")
                ),
                &cancel,
                &|_| {}
            )
            .is_err()
        );
        expect(&mut peer.replies.as_slice(), id, "Failed")?;
        assert_eq!(peer.input.position(), 0);
        peer.replies.clear();
        fs::remove_file(&dir)?;
        fs::create_dir(&dir)?;
        let target = library.pack(&renamed)?;
        let result = receive(
            library,
            catalog,
            &mut peer,
            &header,
            (
                |name: &str, n| name == offered && n > 0,
                |name| {
                    assert_eq!(name, renamed);
                    assert!(target.join(DESCRIPTOR).is_file());
                    stored.set(true);
                },
            ),
            &cancel,
            &|_| {},
        );
        assert_eq!(
            result
                .unwrap_err()
                .downcast_ref::<std::io::Error>()
                .unwrap()
                .kind(),
            ErrorKind::BrokenPipe
        );
        assert!(stored.get() && target.join(RECEIPT).is_file());
        expect(&mut peer.replies.as_slice(), id, "Accepted")?;
        Ok(())
    }
}
