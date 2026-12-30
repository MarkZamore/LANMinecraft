//! File ownership and integrity checks shared by runtime installations.
use crate::Preparation;
use anyhow::{Context, Result, bail, ensure};
use lm_io::{safe_join, write_atomic};
use serde_json::Value;
use sha1::Sha1;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};
use url::Url;

pub fn text<'a>(value: &'a Value, field: &str) -> Result<&'a str> {
    value[field]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .with_context(|| format!("Не задано поле {field}"))
}
pub fn segment(s: &str) -> Result<&str> {
    ensure!(
        !s.is_empty()
            && s.len() <= 255
            && !s.ends_with(['.', ' '])
            && !s.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|'])
            && !s.chars().any(char::is_control),
        "Недопустимое имя файла"
    );
    Ok(s)
}
pub fn read(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    File::open(path)
        .with_context(|| format!("Не удалось открыть {}", path.display()))?
        .take(limit + 1)
        .read_to_end(&mut data)?;
    ensure!(
        data.len() as u64 <= limit,
        "Слишком большой файл {}",
        path.display()
    );
    Ok(data)
}
pub fn json_file(path: &Path, limit: u64) -> Result<Value> {
    let bytes = read(path, limit)?;
    serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes))
        .with_context(|| format!("Невозможно прочитать {}", path.display()))
}
pub fn write_json(path: &Path, value: &Value) -> Result<()> {
    write_atomic(path, &serde_json::to_vec(value)?)
}
pub fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
pub fn verify_hex(hash: &str, len: usize) -> Result<()> {
    ensure!(
        hash.len() == len && hash.bytes().all(|b| b.is_ascii_hexdigit()),
        "Неверная контрольная сумма"
    );
    Ok(())
}
pub fn hash_file(path: &Path, sha1: bool) -> Result<String> {
    let mut from = File::open(path)?;
    if sha1 {
        let mut hash = Sha1::new();
        io::copy(&mut from, &mut hash)?;
        Ok(format!("{:x}", hash.finalize()))
    } else {
        let mut hash = Sha256::new();
        io::copy(&mut from, &mut hash)?;
        Ok(format!("{:x}", hash.finalize()))
    }
}
pub fn matches(path: &Path, size: Option<u64>, hash: Option<&str>) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| {
        m.is_file()
            && m.file_attributes() & 0x400 == 0
            && size.is_none_or(|size| m.len() == size)
            && hash.is_none_or(|hash| {
                hash_file(path, hash.len() == 40).is_ok_and(|s| s.eq_ignore_ascii_case(hash))
            })
    })
}
pub fn file_lock(path: &Path) -> Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .custom_flags(0x00200000)
        .open(path)
        .context("Файлы игры уже используются другим лаунчером")
}
pub fn url(source: &str) -> Result<Url> {
    let mut url = Url::parse(source)?;
    if url.scheme() == "http" {
        url.set_scheme("https")
            .map_err(|_| anyhow::anyhow!("Неверный адрес"))?;
    }
    ensure!(
        url.scheme() == "https"
            && url.host_str().is_some()
            && url.port().is_none()
            && url.username().is_empty()
            && url.password().is_none()
            && url.fragment().is_none(),
        "Недопустимый источник загрузки"
    );
    Ok(url)
}
/// Only a freshly allocated temporary path can be registered for cleanup.
pub struct OwnedPath(pub PathBuf);
impl OwnedPath {
    pub fn release(mut self) -> PathBuf {
        std::mem::take(&mut self.0)
    }
    pub fn directory(parent: &Path, label: &str) -> Result<Self> {
        fs::create_dir_all(parent)?;
        let path = safe_join(parent, Path::new(&format!("{label}-{}", nonce())))?;
        fs::create_dir(&path)?;
        Ok(Self(path))
    }
}
impl Drop for OwnedPath {
    fn drop(&mut self) {
        if self.0.as_os_str().is_empty() {
            return;
        }
        if self.0.is_dir() {
            let _ = fs::remove_dir_all(&self.0);
        } else {
            let _ = fs::remove_file(&self.0);
        }
    }
}
pub fn nonce() -> String {
    static COUNT: AtomicU64 = AtomicU64::new(0);
    format!(
        "{}-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_micros(),
        COUNT.fetch_add(1, Ordering::Relaxed)
    )
}

#[derive(Clone, Debug)]
pub struct FileSpec {
    pub dest: PathBuf,
    pub source: String,
    pub size: Option<u64>,
    pub digest: Option<String>,
}
impl FileSpec {
    pub fn pinned(dest: PathBuf, source: &str, size: u64, digest: &str) -> Result<Self> {
        verify_hex(digest, 64)?;
        ensure!(size > 0, "Не задан размер файла");
        Ok(Self {
            dest,
            source: url(source)?.to_string(),
            size: Some(size),
            digest: Some(digest.to_owned()),
        })
    }
    pub fn valid(&self) -> bool {
        matches(&self.dest, self.size, self.digest.as_deref())
    }
    pub async fn ensure(&self, ctx: &Preparation<'_>, label: &str) -> Result<()> {
        ctx.request.check()?;
        if self.valid() {
            return Ok(());
        }
        self.download(ctx, &|done, expected| {
            ctx.report_bytes(label, done, expected.unwrap_or(0))
        })
        .await
    }
    /// Reports absolute retained bytes for this file. A discarded attempt,
    /// including a failed mirror, relinquishes its contribution to a batch.
    pub async fn download(
        &self,
        ctx: &Preparation<'_>,
        on_bytes: &(dyn Fn(u64, Option<u64>) + Send + Sync),
    ) -> Result<()> {
        ctx.request.check()?;
        ensure!(
            !ctx.request.offline,
            "Не хватает файлов. Для установки требуется интернет ({})",
            self.dest.display()
        );
        ensure!(
            !self.source.is_empty(),
            "Установщик не создал {}",
            self.dest.display()
        );
        let source = url(&self.source)?;
        if let Some(hash) = &self.digest {
            ensure!(
                matches!(hash.len(), 40 | 64),
                "Неверная длина контрольной суммы"
            );
            verify_hex(hash, hash.len())?;
        }
        let parent = self.dest.parent().context("Путь без родительской папки")?;
        fs::create_dir_all(parent)?;
        for attempt in 0..3 {
            ctx.request.check()?;
            let counter = AtomicU64::new(0);
            on_bytes(0, self.size);
            match ctx
                .http
                .download_measured(
                    source.as_str(),
                    &self.dest,
                    self.size,
                    self.digest.as_deref(),
                    &ctx.request.cancel,
                    &|delta, expected| {
                        on_bytes(
                            counter.fetch_add(delta, Ordering::Relaxed) + delta,
                            expected,
                        )
                    },
                )
                .await
            {
                Ok(()) => return Ok(()),
                Err(err) if attempt == 2 => {
                    on_bytes(0, self.size);
                    return Err(err)
                        .with_context(|| format!("Ошибка загрузки {}", self.dest.display()));
                }
                Err(_) => {
                    on_bytes(0, self.size);
                    ctx.request.check()?;
                    tokio::time::sleep(Duration::from_secs(1 << attempt)).await;
                }
            }
        }
        bail!("Ошибка загрузки")
    }
}

#[test]
fn rejects_non_https_origins_and_unsafe_names() {
    for s in ["..", "../app", r"c:\a", "a:stream", "a."] {
        assert!(segment(s).is_err());
    }
    for s in [
        "file:///tmp/file",
        "https://guest@host/path",
        "https://host:3000/",
    ] {
        assert!(url(s).is_err());
    }
}
