use crate::{Limits, files::Stage};
#[cfg(test)]
#[path = "parallel.rs"]
mod parallel;
#[cfg(test)]
#[path = "release_tests.rs"]
mod release_tests;
#[path = "resume.rs"]
mod resume;
use anyhow::{Context, Result, bail, ensure};
use reqwest::{Client, Response, Url, redirect::Policy};
use sha1::Sha1;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{
    io::AsyncWriteExt,
    sync::{Mutex as Gate, Semaphore},
};

struct Target {
    api: String,
    name: String,
}
struct Identity {
    id: u64,
    size: u64,
    sha: String,
}
fn https(u: &Url) -> bool {
    u.scheme() == "https" && u.username().is_empty() && u.password().is_none() && u.port().is_none()
}
fn target(u: &Url) -> Option<Target> {
    if !https(u) || u.host_str() != Some("github.com") {
        return None;
    }
    let parts = u
        .path_segments()?
        .map(|s| {
            percent_encoding::percent_decode_str(s)
                .decode_utf8()
                .map(|s| s.into_owned())
        })
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    let [owner, repo, r, d, tag, name] = parts.as_slice() else {
        return None;
    };
    if r != "releases"
        || d != "download"
        || [owner, repo, tag, name]
            .iter()
            .any(|v| v.is_empty() || *v == "." || *v == ".." || v.chars().any(char::is_control))
        || name.contains(['/', '\\'])
        || !owner
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_".contains(c))
        || !repo
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
    {
        return None;
    }
    let mut api = Url::parse(&format!(
        "https://api.github.com/repos/{owner}/{repo}/releases/tags/"
    ))
    .ok()?;
    api.path_segments_mut().ok()?.pop_if_empty().push(tag);
    Some(Target {
        api: api.to_string(),
        name: name.clone(),
    })
}
fn identity(bytes: &[u8], name: &str) -> Result<Option<Identity>> {
    let doc: serde_json::Value = serde_json::from_slice(bytes)?;
    let mut matches = doc["assets"]
        .as_array()
        .context("Нет списка файлов GitHub")?
        .iter()
        .filter(|a| a["name"] == name);
    let Some(a) = matches.next() else {
        return Ok(None);
    };
    ensure!(
        matches.next().is_none() && a["state"] == "uploaded",
        "Неоднозначная поставка GitHub"
    );
    let id = a["id"].as_u64().unwrap_or_default();
    let size = a["size"].as_u64().unwrap_or_default();
    let sha = a["digest"]
        .as_str()
        .and_then(|v| v.strip_prefix("sha256:"))
        .unwrap_or_default();
    ensure!(
        id > 0
            && size > 0
            && sha.len() == 64
            && sha
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
        "Нет точных данных поставки GitHub"
    );
    Ok(Some(Identity {
        id,
        size,
        sha: sha.into(),
    }))
}
type Metadata = Arc<Gate<Option<(Instant, Vec<u8>)>>>;
/// Classification for endpoint-specific retry policies. Missing classification
/// includes cancellation and local validation failures, never a network outage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HttpFailure {
    Status(u16),
    Transport,
}
impl std::fmt::Display for HttpFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Status(code) => match reqwest::StatusCode::from_u16(*code) {
                Ok(status) => write!(f, "Ошибка HTTP {status}"),
                Err(_) => write!(f, "Ошибка HTTP {code}"),
            },
            Self::Transport => f.write_str("Ошибка соединения"),
        }
    }
}
impl std::error::Error for HttpFailure {}
impl HttpFailure {
    pub fn classify(error: &anyhow::Error) -> Option<Self> {
        if let Some(failure) = error.downcast_ref::<Self>() {
            return Some(*failure);
        }
        let request = error.downcast_ref::<reqwest::Error>()?;
        if let Some(status) = request.status() {
            return Some(Self::Status(status.as_u16()));
        }
        (request.is_timeout() || request.is_connect() || request.is_request())
            .then_some(Self::Transport)
    }
}

#[derive(Clone)]
pub struct Http {
    client: Client,
    limits: Limits,
    hosts: Arc<Mutex<HashMap<String, Arc<Semaphore>>>>,
    meta: Arc<Mutex<HashMap<String, Metadata>>>,
}
impl std::fmt::Debug for Http {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Http").finish_non_exhaustive()
    }
}
fn cancelled(c: &AtomicBool) -> Result<()> {
    ensure!(!c.load(Ordering::Acquire), "Операция отменена");
    Ok(())
}
async fn interruptible<T>(
    cancel: &AtomicBool,
    future: impl Future<Output = Result<T>>,
) -> Result<T> {
    cancelled(cancel)?;
    tokio::pin!(future);
    loop {
        tokio::select! {
            value=&mut future=>return value,
            _=tokio::time::sleep(Duration::from_millis(150))=>cancelled(cancel)?,
        }
    }
}
impl Http {
    pub fn new() -> Result<Self> {
        Self::with_limits(Limits::default())
    }
    pub fn with_limits(limits: Limits) -> Result<Self> {
        let client = Client::builder()
            .user_agent("LANMinecraft/1.0")
            .https_only(true)
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(30))
            .pool_max_idle_per_host(8)
            .pool_idle_timeout(Duration::from_secs(25))
            .redirect(Policy::custom(|a| {
                let valid = a.previous().first().is_some_and(|first| {
                    if target(first).is_some() || first.host_str() == Some("api.github.com") {
                        (first.host_str() == a.url().host_str() && first.path() == a.url().path())
                            || (!first.path().contains("/releases/tags/")
                                && matches!(
                                    a.url().host_str(),
                                    Some(
                                        "release-assets.githubusercontent.com"
                                            | "objects.githubusercontent.com"
                                            | "github-releases.githubusercontent.com"
                                    )
                                ))
                    } else {
                        true
                    }
                });
                if !https(a.url()) || !valid || a.previous().len() > 8 {
                    a.stop()
                } else {
                    a.follow()
                }
            }))
            .build()?;
        Ok(Self {
            client,
            limits,
            hosts: Default::default(),
            meta: Default::default(),
        })
    }
    pub fn limits(&self) -> &Limits {
        &self.limits
    }
    fn request(&self, u: Url) -> reqwest::RequestBuilder {
        self.client
            .get(u)
            .header("Cache-Control", "no-cache, no-store")
            .header("Pragma", "no-cache")
    }
    async fn metadata(&self, t: &Target) -> Result<Identity> {
        let slot = {
            let mut map = self.meta.lock().unwrap_or_else(|e| e.into_inner());
            if map.len() >= 32 {
                map.retain(|_, v| Arc::strong_count(v) > 1);
            }
            map.entry(t.api.clone()).or_default().clone()
        };
        let mut guard = slot.lock().await;
        let json = t.name.to_ascii_lowercase().ends_with(".json");
        if !json
            && let Some((time, data)) = &*guard
            && time.elapsed() < Duration::from_secs(300)
            && let Some(id) = identity(data, &t.name)?
        {
            return Ok(id);
        }
        let mut url = Url::parse(&t.api)?;
        url.query_pairs_mut().append_pair(
            "cache",
            &std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos()
                .to_string(),
        );
        let mut response = self.request(url).send().await?.error_for_status()?;
        ensure!(response.status() == 200, "GitHub API не вернуло метаданные");
        let mut data = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            ensure!(
                data.len() + chunk.len() <= 8 << 20,
                "Превышен предел метаданных"
            );
            data.extend_from_slice(&chunk);
        }
        let id = identity(&data, &t.name)?.context("Файл не найден на GitHub")?;
        ensure!(!json || id.size <= 16 << 20, "Слишком большой JSON GitHub");
        *guard = Some((Instant::now(), data));
        Ok(id)
    }
    async fn response(&self, url: Url, offset: u64) -> Result<(Response, Option<Identity>)> {
        let release = target(&url);
        self.response_for(url, offset, release).await
    }
    async fn response_for(
        &self,
        url: Url,
        offset: u64,
        release: Option<Target>,
    ) -> Result<(Response, Option<Identity>)> {
        let mut direct = self.request(url);
        if offset > 0 {
            direct = direct.header(reqwest::header::RANGE, format!("bytes={offset}-"));
        }
        let Some(t) = release else {
            return Ok((direct.send().await?, None));
        };
        if let Ok(Ok(r)) = tokio::time::timeout(Duration::from_secs(8), direct.send()).await
            && !(r.status().is_server_error()
                || matches!(r.status().as_u16(), 404 | 410 | 408 | 429))
        {
            return Ok((r, None));
        }
        let id = self.metadata(&t).await?;
        let url = Url::parse(&format!(
            "{}/assets/{}",
            t.api.split_once("/tags/").context("Нет тега")?.0,
            id.id
        ))?;
        // Never splice a direct download and an API asset. A complete 200
        // response makes the resumable writer reset its previous prefix.
        let r = self
            .request(url)
            .header("Accept", "application/octet-stream")
            .send()
            .await?;
        ensure!(
            r.status() == 200 && r.content_length().is_none_or(|n| n == id.size),
            "GitHub API не вернуло полный файл указанной длины"
        );
        Ok((r, Some(id)))
    }
    pub async fn get(&self, url: &str, max_bytes: u64, cancel: &AtomicBool) -> Result<Vec<u8>> {
        self.transfer(
            url,
            Request {
                max_bytes,
                size: None,
                hash: None,
                path: None,
                progress: &|_, _| {},
            },
            cancel,
        )
        .await
    }
    pub async fn download(
        &self,
        url: &str,
        destination: &Path,
        size: Option<u64>,
        digest: Option<&str>,
        cancel: &AtomicBool,
        progress: &(dyn Fn(u64) + Send + Sync),
    ) -> Result<()> {
        self.download_measured(url, destination, size, digest, cancel, &|delta, _| {
            progress(delta)
        })
        .await
    }
    /// Same transfer, exposing its verified expected length on each chunk.
    /// Profiles without a size can use the existing response's Content-Length.
    pub async fn download_measured(
        &self,
        url: &str,
        destination: &Path,
        size: Option<u64>,
        digest: Option<&str>,
        cancel: &AtomicBool,
        progress: &(dyn Fn(u64, Option<u64>) + Send + Sync),
    ) -> Result<()> {
        self.transfer(
            url,
            Request {
                max_bytes: size.unwrap_or(16 << 30),
                size,
                hash: digest,
                path: Some(destination),
                progress,
            },
            cancel,
        )
        .await?;
        Ok(())
    }
    async fn transfer(
        &self,
        url: &str,
        options: Request<'_>,
        cancel: &AtomicBool,
    ) -> Result<Vec<u8>> {
        let u = Url::parse(url)?;
        ensure!(https(&u), "Ожидался защищённый источник");
        self.transfer_from(u, options, cancel).await
    }
    async fn transfer_from(
        &self,
        u: Url,
        options: Request<'_>,
        cancel: &AtomicBool,
    ) -> Result<Vec<u8>> {
        let release = target(&u);
        self.transfer_route(u, release, options, cancel).await
    }
    async fn transfer_route(
        &self,
        u: Url,
        release: Option<Target>,
        options: Request<'_>,
        cancel: &AtomicBool,
    ) -> Result<Vec<u8>> {
        let mut proof = Proof::new(options.hash)?;
        let host = self
            .hosts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(u.host_str().unwrap_or_default().to_owned())
            .or_insert_with(|| Arc::new(Semaphore::new(8)))
            .clone();
        let (_permit, mut slot) = interruptible(cancel, async {
            Ok((host.acquire().await?, self.limits.network(cancel).await))
        })
        .await?;
        let result = interruptible(cancel, self.response_for(u, 0, release)).await;
        if result.is_err() {
            slot.congested = true;
        }
        let (mut response, id) = result?;
        if response.status() != 200 {
            slot.congested = response.status().is_server_error() || response.status() == 429;
            bail!(HttpFailure::Status(response.status().as_u16()))
        }
        let length = response.content_length();
        let mut expected = options.size;
        for n in [id.as_ref().map(|a| a.size), length].into_iter().flatten() {
            ensure!(
                n <= options.max_bytes && expected.is_none_or(|v| v == n),
                "Размер ответа отличается от ожидаемого"
            );
            expected = Some(n);
        }
        let mut buf = Vec::new();
        let mut temp = None;
        let mut writer = None;
        if let Some(path) = options.path {
            let p = path.to_owned();
            let (st, f) = tokio::task::spawn_blocking(move || Stage::new(&p)).await??;
            temp = Some(st);
            writer = Some(tokio::io::BufWriter::with_capacity(
                128 << 10,
                tokio::fs::File::from_std(f),
            ));
        }
        while let Some(chunk) = interruptible(cancel, async { Ok(response.chunk().await?) }).await?
        {
            slot.bytes = slot
                .bytes
                .checked_add(chunk.len() as u64)
                .context("Размер вне диапазона")?;
            ensure!(
                slot.bytes <= expected.unwrap_or(options.max_bytes),
                "Загрузка превысила ожидаемый размер"
            );
            proof.feed(&chunk, id.is_some());
            if let Some(w) = &mut writer {
                w.write_all(&chunk).await?
            } else {
                buf.extend_from_slice(&chunk)
            }
            (options.progress)(chunk.len() as u64, expected);
        }
        ensure!(
            expected.is_none_or(|v| v == slot.bytes),
            "Неполная загрузка"
        );
        proof.verify(options.hash, id.as_ref())?;
        if let (Some(path), Some(mut w), Some(stage)) = (options.path, writer, temp) {
            w.flush().await?;
            w.get_ref().sync_all().await?;
            drop(w);
            cancelled(cancel)?;
            let p = path.to_owned();
            tokio::task::spawn_blocking(move || stage.commit(&p)).await??;
        }
        Ok(buf)
    }
}
struct Request<'a> {
    max_bytes: u64,
    size: Option<u64>,
    hash: Option<&'a str>,
    path: Option<&'a Path>,
    progress: &'a (dyn Fn(u64, Option<u64>) + Send + Sync),
}
struct Proof {
    one: Option<Sha1>,
    two: Sha256,
    sha256: bool,
}
impl Proof {
    fn new(hash: Option<&str>) -> Result<Self> {
        ensure!(
            hash.is_none_or(
                |s| matches!(s.len(), 40 | 64) && s.bytes().all(|c| c.is_ascii_hexdigit())
            ),
            "Некорректная контрольная сумма"
        );
        Ok(Self {
            one: hash.filter(|s| s.len() == 40).map(|_| Sha1::new()),
            two: Sha256::new(),
            sha256: hash.is_some_and(|v| v.len() == 64),
        })
    }
    fn feed(&mut self, bytes: &[u8], api: bool) {
        if let Some(h) = &mut self.one {
            h.update(bytes)
        }
        if self.sha256 || api {
            self.two.update(bytes)
        }
    }
    fn verify(self, hash: Option<&str>, api: Option<&Identity>) -> Result<()> {
        let digest = format!("{:x}", self.two.finalize());
        if let Some(id) = api {
            ensure!(id.sha == digest, "SHA-256 GitHub не совпадает")
        }
        if let Some(expected) = hash {
            let actual = self.one.map_or(digest, |h| format!("{:x}", h.finalize()));
            ensure!(
                expected.eq_ignore_ascii_case(&actual),
                "Контрольная сумма файла не совпадает"
            );
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn release_identity() {
        let parse = |s: &str| target(&Url::parse(s).unwrap());
        let t =
            parse("https://github.com/o/re.po/releases/download/tag%2Fa/a%20b.json?x=1").unwrap();
        assert_eq!(t.name, "a b.json");
        assert!(t.api.ends_with("/tags/tag%2Fa"));
        for url in [
            "https://github.com/o/r/releases/download/t/a%2Fb",
            "https://x@github.com/o/r/releases/download/t/a",
            "https://github.com:444/o/r/releases/download/t/a",
        ] {
            assert!(parse(url).is_none())
        }
    }
    #[test]
    fn independent_checks() -> Result<()> {
        let sha = format!("{:x}", Sha256::digest(b"fixture"));
        let one = format!("{:X}", Sha1::digest(b"fixture"));
        let json = serde_json::json!({"name":"a","state":"uploaded","id":1,"size":7,"digest":format!("sha256:{sha}")});
        let bad = serde_json::json!({"assets":[json,json]});
        assert!(identity(&serde_json::to_vec(&bad)?, "a").is_err());
        let data = serde_json::to_vec(&serde_json::json!({"assets":[json]}))?;
        let id = identity(&data, "a")?.unwrap();
        let mut p = Proof::new(Some(&one))?;
        p.feed(b"fixture", true);
        p.verify(Some(&one), Some(&id))?;
        let mut p = Proof::new(Some(&one))?;
        p.feed(b"wrong", true);
        assert!(p.verify(Some(&one), Some(&id)).is_err());
        Ok(())
    }
    #[tokio::test]
    async fn cancelled_before_start() -> Result<()> {
        let http = Http::new()?;
        assert!(
            http.get("https://example.invalid", 50, &AtomicBool::new(true))
                .await
                .unwrap_err()
                .to_string()
                .contains("отменена")
        );
        Ok(())
    }
}
