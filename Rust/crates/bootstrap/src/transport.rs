//! Blocking WinHTTP operations run on the caller's bootstrap worker.
//! Every redirect is validated before WinHTTP receives its destination.
use crate::{
    Cancelled, Notify, Progress,
    native::{check, wide},
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    ffi::c_void,
    io::{self, Write},
    ptr::{null, null_mut},
    time::{Duration, Instant},
};
use windows_sys::{Win32::Networking::WinHttp::*, core::w};

struct Internet(*mut c_void);
impl Internet {
    fn new(raw: *mut c_void) -> Result<Self> {
        if raw.is_null() {
            bail!(io::Error::last_os_error())
        }
        Ok(Self(raw))
    }
    fn header(&self, id: u32) -> Result<Option<String>> {
        let mut value = vec![0u16; 8192];
        let mut size = (value.len() * 2) as u32;
        // SAFETY: size is in bytes and value stays allocated during the call.
        if unsafe {
            WinHttpQueryHeaders(
                self.0,
                id,
                null(),
                value.as_mut_ptr().cast(),
                &mut size,
                null_mut(),
            )
        } == 0
        {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(ERROR_WINHTTP_HEADER_NOT_FOUND as i32) {
                return Ok(None);
            }
            return Err(err.into());
        }
        Ok(Some(String::from_utf16(&value[..size as usize / 2])?))
    }
    fn required(&self, id: u32) -> Result<String> {
        self.header(id)?.context("Отсутствует заголовок ответа")
    }
}
impl Drop for Internet {
    fn drop(&mut self) {
        // SAFETY: each WinHTTP handle has a single owner. Response field order
        // releases request, connection and session in that sequence.
        unsafe {
            WinHttpCloseHandle(self.0);
        }
    }
}

fn endpoint(url: &str) -> Result<(&str, &str)> {
    let authority = url.strip_prefix("https://").context("Требуется HTTPS")?;
    let (host, target) = authority.split_once('/').context("Адрес без пути")?;
    ensure!(
        matches!(
            host,
            "github.com"
                | "api.github.com"
                | "release-assets.githubusercontent.com"
                | "objects.githubusercontent.com"
                | "github-releases.githubusercontent.com"
        ) && !target.is_empty()
            && !target.starts_with('/')
            && !target.contains(['#', '\\'])
            && target.is_ascii()
            && !target.chars().any(|c| c.is_control() || c == ' '),
        "Недопустимый адрес компонента"
    );
    Ok((host, target))
}

struct Response {
    request: Internet,
    _connection: Internet,
    _session: Internet,
    status: u32,
}

fn open(url: &str, offset: u64) -> Result<Response> {
    let mut next = url.to_owned();
    // SAFETY: synchronous calls only, nul-terminated strings live through
    // calls, and each handle owner outlives every child.
    unsafe {
        let session = Internet::new(WinHttpOpen(
            w!("LANMinecraftBootstrap/1"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            null(),
            null(),
            0,
        ))?;
        check(WinHttpSetTimeouts(session.0, 10000, 15000, 15000, 15000))?;
        for _ in 0..=5 {
            let (host, path) = endpoint(&next)?;
            let connection = Internet::new(WinHttpConnect(session.0, wide(host).as_ptr(), 443, 0))?;
            let request = Internet::new(WinHttpOpenRequest(
                connection.0,
                w!("GET"),
                wide(format!("/{path}")).as_ptr(),
                null(),
                null(),
                null(),
                WINHTTP_FLAG_SECURE,
            ))?;
            let policy = WINHTTP_OPTION_REDIRECT_POLICY_NEVER;
            check(WinHttpSetOption(
                request.0,
                WINHTTP_OPTION_REDIRECT_POLICY,
                (&policy as *const u32).cast(),
                4,
            ))?;
            let mut headers = String::from(
                "Accept: application/octet-stream\r\nAccept-Encoding: identity\r\nCache-Control: no-store, no-cache\r\nX-GitHub-Api-Version: 2022-11-28\r\n",
            );
            if offset > 0 {
                headers.push_str(&format!("Range: bytes={offset}-\r\n"))
            }
            check(WinHttpSendRequest(
                request.0,
                wide(headers).as_ptr(),
                u32::MAX,
                null(),
                0,
                0,
                0,
            ))?;
            check(WinHttpReceiveResponse(request.0, null_mut()))?;
            let status = request.required(WINHTTP_QUERY_STATUS_CODE)?.parse()?;
            if matches!(status, 301 | 302 | 303 | 307 | 308) {
                let location = request.required(WINHTTP_QUERY_LOCATION)?;
                next = if location.starts_with('/') && !location.starts_with("//") {
                    format!("https://{host}{location}")
                } else {
                    location
                };
                continue;
            }
            return Ok(Response {
                request,
                _connection: connection,
                _session: session,
                status,
            });
        }
    }
    bail!("Слишком много перенаправлений")
}

fn response_offset(status: u32, range: Option<&str>, offset: u64, total: u64) -> Result<u64> {
    match status {
        200 => Ok(0),
        206 if offset < total
            && range == Some(format!("bytes {offset}-{}/{total}", total - 1).as_str()) =>
        {
            Ok(offset)
        }
        _ => bail!("Ответ HTTP {status} не совпадает с запрошенным диапазоном"),
    }
}

pub(crate) fn notify(
    progress: &mut Notify<'_>,
    stage: &'static str,
    n: u64,
    total: u64,
) -> Result<()> {
    if !progress(Progress {
        stage,
        downloaded: n,
        total,
    }) {
        return Err(Cancelled.into());
    }
    Ok(())
}

pub(crate) fn download(
    url: &str,
    file: &mut std::fs::File,
    total: u64,
    stage: &'static str,
    progress: &mut Notify<'_>,
) -> Result<()> {
    use std::io::{Seek, SeekFrom};
    let mut offset = file.metadata()?.len();
    if offset > total {
        file.set_len(0)?;
        offset = 0
    }
    notify(progress, stage, offset, total)?;
    if offset == total {
        return Ok(());
    }
    let response = open(url, offset)?;
    let n = response_offset(
        response.status,
        response
            .request
            .header(WINHTTP_QUERY_CONTENT_RANGE)?
            .as_deref(),
        offset,
        total,
    )?;
    if n != offset {
        file.set_len(0)?;
    }
    file.seek(SeekFrom::Start(n))?;
    if let Some(len) = response.request.header(WINHTTP_QUERY_CONTENT_LENGTH)? {
        ensure!(len.parse::<u64>()? == total - n, "Неверная длина ответа");
    }
    let end = stream(&response.request, file, n, total, stage, progress)?;
    ensure!(end == total, "Обрыв загрузки компонента");
    file.sync_all()?;
    Ok(())
}

fn stream(
    request: &Internet,
    out: &mut dyn Write,
    mut n: u64,
    total: u64,
    stage: &'static str,
    progress: &mut Notify<'_>,
) -> Result<u64> {
    let deadline = Instant::now() + Duration::from_secs(1800);
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        ensure!(Instant::now() < deadline, "Истекло время ожидания загрузки");
        notify(progress, stage, n, total)?;
        let mut count = 0;
        // SAFETY: synchronous WinHTTP request writes at most buffer.len() bytes.
        check(unsafe {
            WinHttpReadData(
                request.0,
                buffer.as_mut_ptr().cast(),
                buffer.len() as u32,
                &mut count,
            )
        })?;
        if count == 0 {
            return Ok(n);
        }
        ensure!(u64::from(count) <= total - n, "Слишком большой ответ");
        out.write_all(&buffer[..count as usize])?;
        n += u64::from(count);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn accepted_hosts_are_exact() {
        for bad in [
            "http://github.com/a",
            "https://github.com.evil/a",
            "https://github.com:443/a",
            "https://a@github.com/x",
            "https://github.com//x",
            "https://evil.test/x",
        ] {
            assert!(endpoint(bad).is_err());
        }
        assert!(endpoint("https://release-assets.githubusercontent.com/xyz?k=v").is_ok());
    }
    #[test]
    fn ranges_restart_or_resume_only_at_the_verified_boundary() {
        assert_eq!(response_offset(200, None, 17, 20).unwrap(), 0);
        assert_eq!(
            response_offset(206, Some("bytes 17-19/20"), 17, 20).unwrap(),
            17
        );
        assert!(response_offset(206, Some("bytes 16-19/20"), 17, 20).is_err());
        assert!(response_offset(206, Some("bytes 17-22/23"), 17, 20).is_err());
    }
}
