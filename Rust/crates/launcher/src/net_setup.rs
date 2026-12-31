//! Invoked only after the user confirms a vendor install in the desktop UI.
//! No silent switches, downloaded commands or caller-supplied installer paths.
use anyhow::{Context, Result, ensure};
use lm_desktop::Vpn;
use lm_io::Http;
use ring::{
    digest,
    rand::{SecureRandom, SystemRandom},
};
use std::{
    ffi::OsStr,
    fs::{self, File, OpenOptions},
    io::Read,
    os::windows::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};
use windows_sys::Win32::{
    Foundation::{HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0},
    Security::{
        Cryptography::{CERT_NAME_ATTR_TYPE, CertGetNameStringW, szOID_COMMON_NAME},
        WinTrust::*,
    },
    Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
    },
    System::{
        SystemInformation::GetSystemDirectoryW,
        Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject},
    },
    UI::{
        Shell::{SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW},
        WindowsAndMessaging::SW_SHOWNORMAL,
    },
};

struct Package {
    filename: &'static str,
    url: &'static str,
    website: &'static str,
    size: u64,
    sha256: &'static str,
    signer: &'static str,
}

// The vendor can replace a download (particularly Hamachi's unversioned MSI).
// In that case fail closed and point at its site until the new pin is audited.
fn package(vpn: Vpn) -> Package {
    match vpn {
        Vpn::Radmin => Package {
            filename: "Radmin_VPN.exe",
            url: "https://download.radmin-vpn.com/download/files/Radmin_VPN_2.1.4952.2.exe",
            website: "https://www.radmin-vpn.com/ru/",
            size: 55_371_080,
            sha256: "717a87141fd703bb58bb730d3282e31055bf4ea9c319177ade9b793974a7d5a4",
            signer: "Famatech Corp.",
        },
        Vpn::Hamachi => Package {
            filename: "Hamachi.msi",
            url: "https://secure.logmein.com/hamachi.msi",
            website: "https://vpn.net/",
            size: 14_737_408,
            sha256: "91f4cb7e1147a6b59a5418bac548454592d56c3531d936c049abf62f1bba520f",
            signer: "GoTo Technologies USA, LLC",
        },
    }
}

fn wide(s: &OsStr) -> Result<Vec<u16>> {
    let mut text: Vec<_> = s.encode_wide().collect();
    ensure!(!text.contains(&0), "Некорректный путь установщика");
    text.push(0);
    Ok(text)
}

fn verify_publisher(path: &Path, file: &File, expected: &str) -> Result<()> {
    let path = wide(path.as_os_str())?;
    let mut subject = WINTRUST_FILE_INFO {
        cbStruct: size_of::<WINTRUST_FILE_INFO>() as u32,
        pcwszFilePath: path.as_ptr(),
        hFile: file.as_raw_handle(),
        ..Default::default()
    };
    let mut data = WINTRUST_DATA {
        cbStruct: size_of::<WINTRUST_DATA>() as u32,
        dwUIChoice: WTD_UI_NONE,
        fdwRevocationChecks: WTD_REVOKE_WHOLECHAIN,
        dwProvFlags: WTD_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT | WTD_DISABLE_MD2_MD4,
        dwUnionChoice: WTD_CHOICE_FILE,
        Anonymous: WINTRUST_DATA_0 {
            pFile: &mut subject,
        },
        dwStateAction: WTD_STATEACTION_VERIFY,
        ..Default::default()
    };
    let mut policy = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    // All pointers stay live through CLOSE. The signer must be the leaf of
    // the exact chain Windows validated, never a separate embedded certificate.
    let status = unsafe { WinVerifyTrustEx(INVALID_HANDLE_VALUE, &mut policy, &mut data) };
    let mut name = [0u16; 256];
    let len = if status == 0 && !data.hWVTStateData.is_null() {
        unsafe { signer_cn(data.hWVTStateData, &mut name) }
    } else {
        0
    };
    data.dwStateAction = WTD_STATEACTION_CLOSE;
    unsafe { WinVerifyTrustEx(INVALID_HANDLE_VALUE, &mut policy, &mut data) };
    ensure!(
        status == 0,
        "Windows не подтвердила подпись установщика (0x{status:08x})"
    );
    ensure!(
        (2..name.len()).contains(&len)
            && name[..len - 1].iter().copied().eq(expected.encode_utf16()),
        "Неожиданный издатель установщика"
    );
    Ok(())
}

// SAFETY: state is the live verified WinTrust state, destroyed by our caller.
unsafe fn signer_cn(state: HANDLE, name: &mut [u16]) -> usize {
    unsafe {
        let provider = WTHelperProvDataFromStateData(state);
        if provider.is_null() {
            return 0;
        }
        let signer = WTHelperGetProvSignerFromChain(provider, 0, 0, 0);
        if signer.is_null() {
            return 0;
        }
        let cert = WTHelperGetProvCertFromChain(signer, 0);
        if cert.is_null() || (*cert).pCert.is_null() {
            return 0;
        }
        CertGetNameStringW(
            (*cert).pCert,
            CERT_NAME_ATTR_TYPE,
            0,
            szOID_COMMON_NAME.cast(),
            name.as_mut_ptr(),
            name.len() as u32,
        ) as usize
    }
}

fn lock_and_verify(path: &Path, spec: &Package) -> Result<File> {
    let mut file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file()
            && metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
            && metadata.len() == spec.size,
        "Установщик заменён"
    );
    // Recheck the final file under a deny-write/deny-delete handle. The
    // downloader validated the stream before its atomic rename.
    let mut hash = digest::Context::new(&digest::SHA256);
    let mut buf = vec![0; 64 * 1024];
    loop {
        let read = file.read(&mut buf)?;
        if read == 0 {
            break;
        }
        hash.update(&buf[..read]);
    }
    let hash = hash.finish();
    ensure!(
        spec.sha256.is_ascii()
            && spec.sha256.len() == 64
            && hash
                .as_ref()
                .iter()
                .enumerate()
                .all(|(i, &b)| { u8::from_str_radix(&spec.sha256[i * 2..i * 2 + 2], 16) == Ok(b) }),
        "Изменился SHA-256 установщика"
    );
    verify_publisher(path, &file, spec.signer)?;
    Ok(file)
}

fn run_installer(path: &Path, vpn: Vpn) -> Result<()> {
    let mut system = [0u16; 512];
    let n = unsafe { GetSystemDirectoryW(system.as_mut_ptr(), system.len() as u32) } as usize;
    ensure!((1..system.len()).contains(&n), "Папка Windows недоступна");
    let (program, args) = match vpn {
        Vpn::Radmin => (wide(path.as_os_str())?, None),
        Vpn::Hamachi => {
            let exe = PathBuf::from(String::from_utf16(&system[..n])?).join("msiexec.exe");
            let msi = path.to_str().context("Недопустимый путь MSI")?;
            ensure!(!msi.contains('"'), "Недопустимый путь MSI");
            (
                wide(exe.as_os_str())?,
                Some(wide(OsStr::new(&format!("/i \"{msi}\" /norestart")))?),
            )
        }
    };
    let mut launch = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: windows_sys::core::w!("runas"),
        lpFile: program.as_ptr(),
        lpParameters: args.as_ref().map_or(std::ptr::null(), |a| a.as_ptr()),
        lpDirectory: system.as_ptr(),
        nShow: SW_SHOWNORMAL,
        ..Default::default()
    };
    if unsafe { ShellExecuteExW(&mut launch) } == 0 {
        return Err(std::io::Error::last_os_error()).context("Установка отменена или недоступна");
    }
    ensure!(!launch.hProcess.is_null(), "Нет процесса установки");
    // SEE_MASK_NOCLOSEPROCESS transfers the handle to us.
    let child = unsafe { OwnedHandle::from_raw_handle(launch.hProcess) };
    let mut exit = 0;
    ensure!(
        unsafe { WaitForSingleObject(child.as_raw_handle(), INFINITE) } == WAIT_OBJECT_0
            && unsafe { GetExitCodeProcess(child.as_raw_handle(), &mut exit) } != 0,
        "Не удалось проверить результат установки"
    );
    ensure!(
        matches!(exit, 0 | 3010 | 1641),
        "Установщик завершился с кодом {exit}"
    );
    Ok(())
}

struct Download {
    path: PathBuf,
    directory: PathBuf,
    guard: Option<File>,
    _parents: Vec<File>,
}

impl Download {
    fn create(minecraft: &Path, spec: &Package) -> Result<Self> {
        // Isolate elevated installers from other downloads and their DLLs.
        // Never reuse a directory, even after an aborted install.
        let mut random = [0u8; 16];
        SystemRandom::new()
            .fill(&mut random)
            .map_err(|_| anyhow::anyhow!("Не удалось подготовить папку установщика"))?;
        let directory = minecraft
            .join("Personal/Temp")
            .join(format!("VpnSetup-{:032x}", u128::from_le_bytes(random)));
        let parents = lm_io::guard_parents(&directory)?;
        fs::create_dir(&directory)?;
        let guard = lm_io::guard_directory(&directory)?;
        Ok(Self {
            path: directory.join(spec.filename),
            directory,
            guard: Some(guard),
            _parents: parents,
        })
    }
    fn check_directory(&self) -> Result<()> {
        for entry in fs::read_dir(&self.directory)? {
            ensure!(
                entry?.path() == self.path,
                "В папке установщика обнаружены посторонние файлы"
            );
        }
        Ok(())
    }
}
impl Drop for Download {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
        drop(self.guard.take());
        let _ = fs::remove_dir(&self.directory);
    }
}

// Drop the read lock before removing the download, even if the caller is
// cancelled while the blocking verifier is returning its result.
struct Verified {
    _lock: File,
    download: Download,
}

pub async fn install(http: &Http, minecraft: &Path, vpn: Vpn, cancel: &AtomicBool) -> Result<()> {
    ensure!(!cancel.load(Ordering::Acquire), "Установка отменена");
    let spec = package(vpn);
    let download = Download::create(minecraft, &spec)?;
    let website = spec.website;
    let hint =
        || format!("Не удалось получить проверенный установщик. Официальный сайт — {website}");
    http.download(
        spec.url,
        &download.path,
        Some(spec.size),
        Some(spec.sha256),
        cancel,
        &|_| {},
    )
    .await
    .with_context(hint)?;
    let verified = tokio::task::spawn_blocking(move || {
        lock_and_verify(&download.path, &spec).map(|lock| Verified {
            _lock: lock,
            download,
        })
    })
    .await?
    .with_context(hint)?;
    ensure!(!cancel.load(Ordering::Acquire), "Установка отменена");
    tokio::task::spawn_blocking(move || run_verified(verified, vpn)).await?
}

fn run_verified(verified: Verified, vpn: Vpn) -> Result<()> {
    verified.download.check_directory()?;
    run_installer(&verified.download.path, vpn)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installer_binds_each_product_to_its_signed_package() -> Result<()> {
        for (vpn, host, file) in [
            (
                Vpn::Radmin,
                "https://download.radmin-vpn.com/",
                "Radmin_VPN.exe",
            ),
            (Vpn::Hamachi, "https://secure.logmein.com/", "Hamachi.msi"),
        ] {
            let spec = package(vpn);
            assert!(spec.url.starts_with(host));
            assert_eq!(spec.filename, file);
            assert!(spec.size > 0 && spec.size < 100 * 1024 * 1024);
            assert_eq!(spec.sha256.len(), 64);
            assert!(spec.sha256.bytes().all(|c| c.is_ascii_hexdigit()));
            assert!(!spec.signer.is_empty());
            // The test binary is never a valid package, regardless of its signature.
            assert!(lock_and_verify(&std::env::current_exe()?, &spec).is_err());
            if let Some(root) = std::env::var_os("LANMINECRAFT_VPN_FIXTURES") {
                let path = Path::new(&root).join(file);
                let lock = lock_and_verify(&path, &spec)?;
                assert!(verify_publisher(&path, &lock, "Wrong publisher").is_err());
                assert!(OpenOptions::new().write(true).open(&path).is_err());
            }
        }
        Ok(())
    }

    #[test]
    fn installer_rejects_nul_paths_and_wrong_publishers() -> Result<()> {
        assert!(wide(OsStr::new("file\0.exe")).is_err());
        let exe = std::env::current_exe()?;
        let file = File::open(&exe)?;
        assert!(verify_publisher(&exe, &file, package(Vpn::Radmin).signer).is_err());
        Ok(())
    }

    #[test]
    fn incomplete_download_isolated_and_removed_without_executing() -> Result<()> {
        let root =
            std::env::current_exe()?.with_file_name(format!("vpn-setup-{}", std::process::id()));
        fs::create_dir(&root)?;
        let spec = package(Vpn::Radmin);
        let download = Download::create(&root, &spec)?;
        let owned = download.directory.clone();
        fs::write(&download.path, [0u8; 128])?;
        let adjacent = owned.join("unexpected.dll");
        fs::write(&adjacent, b"")?;
        assert!(download.check_directory().is_err());
        fs::remove_file(adjacent)?;
        download.check_directory()?;
        assert!(lock_and_verify(&download.path, &spec).is_err());
        drop(download);
        assert!(!owned.exists());
        fs::remove_dir(root.join("Personal/Temp"))?;
        fs::remove_dir(root.join("Personal"))?;
        fs::remove_dir(root)?;
        Ok(())
    }
}
