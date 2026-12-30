//! Resume only a pinned, independently verifiable object. A partial file
//! may contain arbitrary bytes. Neither its name nor its length proves it.
use super::*;
use tokio::io::{AsyncReadExt, AsyncSeekExt, BufWriter};

enum Progress<'a> {
    Delta(&'a (dyn Fn(u64) + Send + Sync)),
    Position(&'a (dyn Fn(u64) + Send + Sync)),
}

struct Transfer<'a> {
    http: &'a Http,
    source: Url,
    size: u64,
    hash: &'a str,
    cancel: &'a AtomicBool,
    progress: Progress<'a>,
    reported: u64,
}

impl Http {
    /// Same contract as download. Resume requires an exact size and digest.
    pub async fn download_resumable(
        &self,
        url: &str,
        destination: &Path,
        size: Option<u64>,
        digest: Option<&str>,
        cancel: &AtomicBool,
        progress: &(dyn Fn(u64) + Send + Sync),
    ) -> Result<()> {
        let (Some(size), Some(hash)) = (size, digest) else {
            return self
                .download(url, destination, size, digest, cancel, progress)
                .await;
        };
        self.resume_pinned(
            url,
            destination,
            size,
            hash,
            cancel,
            Progress::Delta(progress),
        )
        .await
    }

    /// Reports absolute retained bytes for one pinned object. The position
    /// can fall when a refused range or a failed hash discards a partial file.
    /// Only a successful return confirms the digest and final publication.
    pub async fn download_resumable_position(
        &self,
        url: &str,
        destination: &Path,
        size: u64,
        hash: &str,
        cancel: &AtomicBool,
        progress: &(dyn Fn(u64) + Send + Sync),
    ) -> Result<()> {
        self.resume_pinned(
            url,
            destination,
            size,
            hash,
            cancel,
            Progress::Position(progress),
        )
        .await
    }

    async fn resume_pinned(
        &self,
        url: &str,
        destination: &Path,
        size: u64,
        hash: &str,
        cancel: &AtomicBool,
        progress: Progress<'_>,
    ) -> Result<()> {
        let source = Url::parse(url)?;
        ensure!(https(&source), "Ожидался защищённый источник");
        Transfer {
            http: self,
            source,
            size,
            hash,
            cancel,
            progress,
            reported: 0,
        }
        .run(destination)
        .await
    }
}

impl Transfer<'_> {
    fn report(&mut self, bytes: u64) {
        match self.progress {
            Progress::Delta(f) if bytes > self.reported => f(bytes - self.reported),
            Progress::Position(f) if bytes != self.reported => f(bytes),
            _ => return,
        };
        self.reported = bytes;
    }
    async fn run(mut self, destination: &Path) -> Result<()> {
        cancelled(self.cancel)?;
        Proof::new(Some(self.hash))?;
        let path = destination.to_owned();
        let (stage, file) = tokio::task::spawn_blocking(move || Stage::resume(&path)).await??;
        let mut file = tokio::fs::File::from_std(file);
        for n in 0..3 {
            cancelled(self.cancel)?;
            if n > 0 {
                interruptible(self.cancel, async {
                    tokio::time::sleep(Duration::from_millis(250 * n)).await;
                    Ok(())
                })
                .await?;
            }
            let mut offset = file.metadata().await?.len();
            if offset > self.size {
                file.set_len(0).await?;
                self.report(0);
                offset = 0;
            }
            let result = async {
                let api = if offset == self.size {
                    None
                } else {
                    self.receive(&mut file, offset).await?
                };
                cancelled(self.cancel)?;
                self.verify(&mut file, api.as_ref()).await
            }
            .await;
            if let Err(err) = result {
                cancelled(self.cancel)?;
                if n == 2 {
                    return Err(err);
                }
                continue;
            }
            self.report(self.size);
            file.sync_all().await?;
            drop(file);
            cancelled(self.cancel)?;
            let path = destination.to_owned();
            return tokio::task::spawn_blocking(move || stage.commit(&path)).await?;
        }
        bail!("Не удалось завершить загрузку")
    }
    async fn receive(
        &mut self,
        file: &mut tokio::fs::File,
        offset: u64,
    ) -> Result<Option<Identity>> {
        let host = self
            .http
            .hosts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(self.source.host_str().unwrap_or_default().to_owned())
            .or_insert_with(|| Arc::new(Semaphore::new(8)))
            .clone();
        let (_permit, mut slot) = interruptible(self.cancel, async {
            Ok((
                host.acquire().await?,
                self.http.limits.network(self.cancel).await,
            ))
        })
        .await?;
        let response =
            interruptible(self.cancel, self.http.response(self.source.clone(), offset)).await;
        if response.is_err() {
            slot.congested = true;
        }
        let (mut response, api) = response?;
        let status = response.status().as_u16();
        slot.congested = response.status().is_server_error() || status == 429;
        if status == 416 && offset > 0 {
            file.set_len(0).await?;
            self.report(0);
            bail!("Сервер отклонил диапазон. Повтор с начала.")
        }
        ensure!(
            api.as_ref().is_none_or(|id| id.size == self.size
                && (self.hash.len() != 64 || self.hash.eq_ignore_ascii_case(&id.sha))),
            "Ожидался другой объект GitHub"
        );
        let start = match status {
            200 => 0,
            206 => {
                let expected = format!("bytes {offset}-{}/{}", self.size - 1, self.size);
                let mut ranges = response
                    .headers()
                    .get_all(reqwest::header::CONTENT_RANGE)
                    .iter();
                if ranges
                    .next()
                    .and_then(|v| v.to_str().ok())
                    .is_none_or(|v| !v.eq_ignore_ascii_case(&expected))
                    || ranges.next().is_some()
                {
                    file.set_len(0).await?;
                    self.report(0);
                    bail!("Получен неверный диапазон байтов")
                }
                offset
            }
            _ => bail!("Ошибка HTTP {status}"),
        };
        ensure!(
            response
                .content_length()
                .is_none_or(|n| n == self.size - start),
            "Размер ответа отличается от ожидаемого"
        );
        if start == 0 {
            file.set_len(0).await?;
            self.report(0);
        }
        file.seek(std::io::SeekFrom::Start(start)).await?;
        self.report(start);
        let mut output = BufWriter::with_capacity(128 << 10, file);
        let received: Result<()> = async {
            while let Some(chunk) =
                interruptible(self.cancel, async { Ok(response.chunk().await?) }).await?
            {
                let next = slot
                    .bytes
                    .checked_add(chunk.len() as u64)
                    .context("Размер вне диапазона")?;
                ensure!(
                    next <= self.size - start,
                    "Загрузка превысила ожидаемый размер"
                );
                output.write_all(&chunk).await?;
                slot.bytes = next;
                self.report(start + next);
            }
            ensure!(slot.bytes == self.size - start, "Неполная загрузка");
            Ok(())
        }
        .await;
        // Keep only the bytes actually delivered on interruption. Incomplete
        // content is never published and every later attempt verifies all bytes.
        output.flush().await?;
        if received.is_err()
            && slot.bytes == self.size - start
            && !self.cancel.load(Ordering::Acquire)
        {
            // An invalid trailer or excess byte after an otherwise complete
            // body must not become a local success on the next attempt.
            output.get_mut().set_len(0).await?;
            self.report(0);
        }
        received?;
        Ok(api)
    }
    async fn verify(&mut self, file: &mut tokio::fs::File, api: Option<&Identity>) -> Result<()> {
        let (_disk, _cpu) = interruptible(self.cancel, async {
            Ok((self.http.limits.disk().await, self.http.limits.cpu().await))
        })
        .await?;
        file.rewind().await?;
        let mut digest = Proof::new(Some(self.hash))?;
        let mut buffer = vec![0u8; 256 << 10];
        let mut total = 0u64;
        loop {
            cancelled(self.cancel)?;
            let n = file.read(&mut buffer).await?;
            if n == 0 {
                break;
            }
            total = total
                .checked_add(n as u64)
                .context("Размер вне диапазона")?;
            ensure!(total <= self.size, "Загрузка длиннее ожидаемой");
            digest.feed(&buffer[..n], api.is_some());
        }
        ensure!(total == self.size, "Неполный файл");
        if let Err(e) = digest.verify(Some(self.hash), api) {
            file.set_len(0).await?;
            self.report(0);
            return Err(e);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, io, path::PathBuf, sync::atomic::AtomicUsize};
    use tokio::{net::TcpListener, task::JoinHandle};
    struct Sandbox {
        dir: PathBuf,
        output: PathBuf,
        part: PathBuf,
    }
    impl Sandbox {
        fn new() -> Result<Self> {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let dir = std::env::current_exe()?.parent().unwrap().join(format!(
                "resume-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&dir)?;
            let s = Self {
                output: dir.join("объект без расширения"),
                part: dir.join("объект без расширения.part"),
                dir,
            };
            fs::write(&s.output, b"previous")?;
            Ok(s)
        }
    }
    impl Drop for Sandbox {
        fn drop(&mut self) {
            for file in [&self.output, &self.part, &self.dir.join("other")] {
                let _ = fs::remove_file(file);
            }
            let _ = fs::remove_dir(&self.dir);
        }
    }
    type Exchange = (usize, &'static str, &'static str, usize, &'static str);
    async fn fixture(sequence: Vec<Exchange>) -> Result<(Url, JoinHandle<io::Result<()>>)> {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let url = Url::parse(&format!("http://{}/object", listener.local_addr()?))?;
        let task = tokio::spawn(async move {
            for (offset, status, range, length, body) in sequence {
                let (mut stream, addr) =
                    tokio::time::timeout(Duration::from_secs(4), listener.accept()).await??;
                assert!(addr.ip().is_loopback());
                let mut req = Vec::new();
                while !req.ends_with(b"\r\n\r\n") {
                    req.push(stream.read_u8().await?);
                    assert!(req.len() <= 4096);
                }
                let header = String::from_utf8(req).unwrap().to_ascii_lowercase();
                if offset > 0 {
                    assert!(
                        header.contains(&format!("\r\nrange: bytes={offset}-\r\n")),
                        "{header}"
                    )
                } else {
                    assert!(!header.contains("\r\nrange:"))
                }
                let range = if range.is_empty() {
                    String::new()
                } else {
                    format!("Content-Range: {range}\r\n")
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {length}\r\n{range}Connection: close\r\n\r\n{body}"
                );
                stream.write_all(response.as_bytes()).await?;
                stream.shutdown().await?;
            }
            Ok(())
        });
        Ok((url, task))
    }
    const OK: Exchange = (0, "200 OK", "", 6, "abcdef");
    const PART: Exchange = (3, "206 Partial Content", "bytes 3-5/6", 3, "def");

    async fn exercise(
        s: &Sandbox,
        sequence: Vec<Exchange>,
        cancel: &AtomicBool,
        progress: &(dyn Fn(u64) + Send + Sync),
    ) -> Result<()> {
        exercise_progress(s, sequence, cancel, Progress::Delta(progress)).await
    }

    async fn exercise_progress(
        s: &Sandbox,
        sequence: Vec<Exchange>,
        cancel: &AtomicBool,
        progress: Progress<'_>,
    ) -> Result<()> {
        let (source, server) = fixture(sequence).await?;
        // The production transport still enforces HTTPS. Only this local
        // in-process fixture is allowed to bypass it, with no proxy or redirect.
        let mut http = Http::with_limits(Limits::fixed(1, 1, 1))?;
        http.client = Client::builder()
            .no_proxy()
            .redirect(Policy::none())
            .build()?;
        let hash = format!("{:x}", Sha256::digest(b"abcdef"));
        let result = Transfer {
            http: &http,
            source,
            size: 6,
            hash: &hash,
            cancel,
            progress,
            reported: 0,
        }
        .run(&s.output)
        .await;
        server.await??;
        result
    }

    #[tokio::test]
    async fn retained_position_retracts_discarded_bytes_before_retry() -> Result<()> {
        let truncated = (0, "200 OK", "", 6, "abc");
        for (sequence, discarded) in [
            (vec![(0, "200 OK", "", 6, "badbad"), OK], 6),
            (vec![truncated, (3, "200 OK", "", 6, "abcdef")], 3),
            (
                vec![
                    truncated,
                    (3, "416 Range Not Satisfiable", "bytes */6", 0, ""),
                    OK,
                ],
                3,
            ),
        ] {
            let s = Sandbox::new()?;
            let positions = std::sync::Mutex::new(Vec::new());
            exercise_progress(
                &s,
                sequence,
                &AtomicBool::new(false),
                Progress::Position(&|n| positions.lock().unwrap().push(n)),
            )
            .await?;
            let positions = positions.into_inner().unwrap();
            assert!(
                positions.windows(2).any(|pair| pair == [discarded, 0]),
                "{positions:?}"
            );
            assert_eq!(positions.last(), Some(&6));
            assert_eq!(fs::read(&s.output)?, b"abcdef");
        }
        Ok(())
    }

    #[tokio::test]
    async fn resume_partial_or_ignore_range_on_full_response() -> Result<()> {
        for (prefix, answers) in [
            ("abc", vec![PART]),
            ("abc", vec![(3, "200 OK", "", 6, "abcdef")]),
            ("too long", vec![OK]),
            ("", vec![(0, "200 OK", "", 6, "abc"), PART]),
            (
                "abc",
                vec![(3, "416 Range Not Satisfiable", "bytes */6", 0, ""), OK],
            ),
            (
                "abc",
                vec![(3, "206 Partial Content", "bytes 2-4/6", 3, "cde"), OK],
            ),
            (
                "abc",
                vec![(3, "206 Partial Content", "bytes 3-5/6", 2, "de"), PART],
            ),
            ("bad", vec![PART, OK]),
        ] {
            let s = Sandbox::new()?;
            fs::write(&s.part, prefix)?;
            let bytes = std::sync::atomic::AtomicU64::new(0);
            exercise(&s, answers, &AtomicBool::new(false), &|n| {
                bytes.fetch_add(n, Ordering::Relaxed);
            })
            .await?;
            assert_eq!(bytes.load(Ordering::Relaxed), 6);
            assert_eq!(fs::read(&s.output)?, b"abcdef");
            assert!(!s.part.exists());
        }
        Ok(())
    }

    #[tokio::test]
    async fn abort_keeps_prefix_only_and_next_launch_can_resume() -> Result<()> {
        let s = Sandbox::new()?;
        let cancel = AtomicBool::new(false);
        let result = exercise(&s, vec![(0, "200 OK", "", 6, "abc")], &cancel, &|_| {
            cancel.store(true, Ordering::Release)
        })
        .await;
        assert!(result.is_err() && cancel.load(Ordering::Acquire));
        assert_eq!(fs::read(&s.output)?, b"previous");
        assert_eq!(fs::read(&s.part)?, b"abc");
        exercise(&s, vec![PART], &AtomicBool::new(false), &|_| {}).await?;
        assert_eq!(fs::read(&s.output)?, b"abcdef");
        Ok(())
    }

    #[tokio::test]
    async fn persistent_bad_bytes_never_replace_destination() -> Result<()> {
        for response in [
            (0, "200 OK", "", 6, "badbad"),
            (0, "200 OK", "", 7, "abcdefg"),
            (0, "206 Partial Content", "", 6, "abcdef"),
        ] {
            let s = Sandbox::new()?;
            assert!(
                exercise(&s, vec![response; 3], &AtomicBool::new(false), &|_| {})
                    .await
                    .is_err()
            );
            assert_eq!(fs::read(&s.output)?, b"previous");
        }
        Ok(())
    }
    #[tokio::test]
    async fn verified_complete_part_is_reused_without_any_socket() -> Result<()> {
        let s = Sandbox::new()?;
        let http = Http::new()?;
        fs::write(&s.part, b"abcdef")?;
        let hash = format!("{:x}", Sha1::digest(b"abcdef"));
        assert!(
            http.download_resumable(
                "http://example.invalid",
                &s.output,
                Some(6),
                Some(&hash),
                &AtomicBool::new(false),
                &|_| {}
            )
            .await
            .is_err()
        );
        http.download_resumable(
            "https://example.invalid",
            &s.output,
            Some(6),
            Some(&hash),
            &AtomicBool::new(false),
            &|_| {},
        )
        .await?;
        assert_eq!(fs::read(&s.output)?, b"abcdef");
        Ok(())
    }
    #[test]
    fn refuses_hardlinks_before_mutation_and_holds_exclusive_ownership() -> Result<()> {
        let s = Sandbox::new()?;
        let other = s.dir.join("other");
        fs::write(&other, b"private file")?;
        fs::hard_link(&other, &s.part)?;
        assert!(Stage::resume(&s.output).is_err());
        assert_eq!(fs::read(&other)?, b"private file");
        fs::remove_file(&s.part)?;
        let (stage, writer) = Stage::resume(&s.output)?;
        assert!(Stage::resume(&s.output).is_err());
        assert!(fs::rename(&s.part, &other).is_err());
        drop(writer);
        drop(stage);
        assert!(s.part.is_file());
        assert_eq!(fs::read(&other)?, b"private file");
        Ok(())
    }
}
