//! Read-only hint for a portable first session. No identity, ticket or network
//! permission ever comes from these files. Only OnlineEvent::Connected binds one.
use std::{
    fs::File,
    io::Read,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
    ptr,
};
use windows_sys::{
    Win32::{
        Foundation::{HANDLE, INVALID_HANDLE_VALUE, WAIT_TIMEOUT},
        Storage::FileSystem::*,
        System::{Registry::*, Threading::*},
    },
    core::{PCWSTR, w},
};
const STEAM: PCWSTR = w!(r"Software\Valve\Steam");
const ACTIVE: PCWSTR = w!(r"Software\Valve\Steam\ActiveProcess");
const MAX_VDF: u64 = 1024 * 1024;

fn value(key: PCWSTR, name: PCWSTR, kind: u32, dst: &mut [u16]) -> bool {
    let mut size = size_of_val(dst) as u32;
    // SAFETY: static terminated names and writable buffer sized in bytes.
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key,
            name,
            kind,
            ptr::null_mut(),
            dst.as_mut_ptr().cast(),
            &mut size,
        ) == 0
            && (kind != RRF_RT_REG_DWORD || size == 4)
    }
}
fn number(name: PCWSTR) -> u32 {
    let mut data = [0; 2];
    if value(ACTIVE, name, RRF_RT_REG_DWORD, &mut data) {
        u32::from(data[0]) | (u32::from(data[1]) << 16)
    } else {
        0
    }
}
fn ended(handle: HANDLE) -> bool {
    // SAFETY: the caller retains the owned handle throughout this nonblocking check.
    unsafe { WaitForSingleObject(handle, 0) != WAIT_TIMEOUT }
}
struct Client {
    handle: OwnedHandle,
    pid: u32,
    dir: PathBuf,
}
fn client() -> Option<Client> {
    let pid = number(w!("pid"));
    if pid == 0 {
        return None;
    }
    // SAFETY: request only image identification and exit notification.
    let raw = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid,
        )
    };
    if raw.is_null() {
        return None;
    }
    // SAFETY: unique owner of the successful OpenProcess result.
    let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut name = [0u16; 1024];
    let mut n = name.len() as u32;
    // SAFETY: handle is live and n is the capacity in WCHARs.
    if unsafe { QueryFullProcessImageNameW(raw, 0, name.as_mut_ptr(), &mut n) } == 0 || ended(raw) {
        return None;
    }
    let image = String::from_utf16(&name[..n as usize]).ok()?;
    if !value(STEAM, w!("SteamExe"), RRF_RT_REG_SZ, &mut name) {
        return None;
    }
    let expected = String::from_utf16(&name[..name.iter().position(|c| *c == 0)?]).ok()?;
    let path = Path::new(&image);
    if !image.eq_ignore_ascii_case(&expected.replace('/', "\\"))
        || !path.file_name()?.eq_ignore_ascii_case("steam.exe")
        || !matches!(image.as_bytes(), [_, b':', b'\\', ..])
    {
        return None;
    }
    Some(Client {
        handle,
        pid,
        dir: path.parent()?.join("config"),
    })
}

pub(super) fn running() -> bool {
    client().is_some()
}

// Valve KeyValues: consume the complete users object. Never fall back to the
// last login, the first record, AccountName or a partially written file.
fn quoted(s: &mut &str) -> Option<String> {
    let mut chars = s.trim_start().strip_prefix('"')?.chars();
    let mut out = String::new();
    loop {
        match chars.next()? {
            '"' => {
                *s = chars.as_str();
                return Some(out);
            }
            '\\' => match chars.next()? {
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                other => {
                    out.push('\\');
                    out.push(other)
                }
            },
            c => out.push(c),
        }
    }
}
fn brace(s: &mut &str, c: char) -> bool {
    if let Some(rest) = s.trim_start().strip_prefix(c) {
        *s = rest;
        true
    } else {
        false
    }
}
fn persona(s: &str, id: u32) -> Option<String> {
    let mut s = s.trim_start_matches('\u{feff}');
    if id == 0 || !quoted(&mut s)?.eq_ignore_ascii_case("users") || !brace(&mut s, '{') {
        return None;
    }
    let wanted = (76_561_197_960_265_728u64 + u64::from(id)).to_string();
    let mut found = None;
    while !brace(&mut s, '}') {
        let selected = quoted(&mut s)? == wanted;
        if !brace(&mut s, '{') || (selected && found.is_some()) {
            return None;
        }
        let mut name = None;
        while !brace(&mut s, '}') {
            let key = quoted(&mut s)?;
            let text = quoted(&mut s)?;
            if selected && key.eq_ignore_ascii_case("PersonaName") {
                if name.is_some()
                    || text.trim().is_empty()
                    || text.len() > 128
                    || text.chars().any(char::is_control)
                {
                    return None;
                }
                name = Some(text);
            }
        }
        if selected {
            found = Some(name?)
        }
    }
    if s.trim().is_empty() { found } else { None }
}
impl Client {
    fn persona(&self) -> Option<String> {
        let id = number(w!("ActiveUser"));
        if id == 0 {
            return None;
        }
        let path = lm_io::safe_join(&self.dir, Path::new("loginusers.vdf")).ok()?;
        let file = File::open(path).ok()?;
        if file.metadata().ok()?.len() > MAX_VDF {
            return None;
        }
        let mut s = String::new();
        file.take(MAX_VDF + 1).read_to_string(&mut s).ok()?;
        if s.len() as u64 > MAX_VDF {
            return None;
        }
        let name = persona(&s, id)?;
        (number(w!("ActiveUser")) == id
            && number(w!("pid")) == self.pid
            && !ended(self.handle.as_raw_handle()))
        .then_some(name)
    }
}

struct Registry(HKEY, OwnedHandle);
impl Drop for Registry {
    fn drop(&mut self) {
        // SAFETY: unregister before the event is released.
        unsafe {
            RegCloseKey(self.0);
        }
    }
}
impl Registry {
    fn watch() -> Option<Self> {
        // SAFETY: all names are fixed and terminated. Close each opened key
        // before replacing the watch, including on a deletion or failed arm.
        unsafe {
            let raw = CreateEventW(ptr::null(), 0, 0, ptr::null());
            if raw.is_null() {
                return None;
            }
            let event = OwnedHandle::from_raw_handle(raw);
            for key in [ACTIVE, STEAM, w!(r"Software\Valve"), w!("Software")] {
                let mut h = ptr::null_mut();
                if RegOpenKeyExW(HKEY_CURRENT_USER, key, 0, KEY_NOTIFY, &mut h) != 0 {
                    continue;
                }
                let watch = Self(h, event);
                if RegNotifyChangeKeyValue(
                    h,
                    0,
                    REG_NOTIFY_CHANGE_NAME | REG_NOTIFY_CHANGE_LAST_SET,
                    raw,
                    1,
                ) != 0
                {
                    return None;
                }
                return Some(watch);
            }
        }
        None
    }
}
struct Changes(HANDLE);
impl Changes {
    fn watch(dir: &Path) -> Option<Self> {
        let path: Vec<_> = dir.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: the path is terminated and the change handle is uniquely owned.
        let h = unsafe {
            FindFirstChangeNotificationW(
                path.as_ptr(),
                0,
                FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_LAST_WRITE,
            )
        };
        (h != INVALID_HANDLE_VALUE && !h.is_null()).then(|| Self(h))
    }
}
impl Drop for Changes {
    fn drop(&mut self) {
        // SAFETY: only successful FindFirstChangeNotificationW returns reach here.
        unsafe {
            FindCloseChangeNotification(self.0);
        }
    }
}

/// Kept on the existing launcher worker. No new thread, timer or disk poll.
#[derive(Default)]
pub(super) struct Watch {
    registry: Option<Registry>,
    process: Option<Client>,
    files: Option<Changes>,
}
impl Watch {
    fn unchanged(&self) -> bool {
        let Some(registry) = &self.registry else {
            return false;
        };
        let mut handles = [registry.1.as_raw_handle(), ptr::null_mut(), ptr::null_mut()];
        let mut count = 1;
        if let Some(process) = &self.process {
            handles[count] = process.handle.as_raw_handle();
            count += 1;
        }
        if let Some(files) = &self.files {
            handles[count] = files.0;
            count += 1;
        }
        // SAFETY: the worker owns all count handles for this zero-time check.
        unsafe { WaitForMultipleObjects(count as u32, handles.as_ptr(), 0, 0) == WAIT_TIMEOUT }
    }
    pub(super) fn update(&mut self) -> Option<Option<String>> {
        if self.unchanged() {
            return None;
        }
        self.registry = Registry::watch();
        self.process = client();
        self.files = self.process.as_ref().and_then(|p| Changes::watch(&p.dir));
        Some(
            self.process
                .as_ref()
                .map(|p| p.persona().unwrap_or_default()),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const USERS: &str = r#""users" {
        "76561197960265729" { "AccountName" "private" "PersonaName" "First" "MostRecent" "1" }
        "76561197960265730" { "PersonaName" "Игрок \"2\"" "RememberPassword" "1" }
    }"#;
    #[test]
    fn only_the_active_id_selects_a_persona() {
        assert_eq!(persona(USERS, 2).as_deref(), Some("Игрок \"2\""));
        assert_eq!(persona(USERS, 1).as_deref(), Some("First"));
        assert_eq!(persona(USERS, 0), None);
        assert_eq!(persona(USERS, 3), None);
        assert_eq!(persona(&USERS.replace("PersonaName", "Unknown"), 1), None);
    }
    #[test]
    fn incomplete_duplicate_or_unsafe_names_are_never_shown() {
        for input in [
            &USERS[..USERS.len() - 1],
            &USERS.replace("First", ""),
            &USERS.replace("First", "Bad\nName"),
            &USERS.replace("76561197960265730", "76561197960265729"),
            &USERS.replace("MostRecent", "PersonaName"),
            &USERS.replace("First", &"a".repeat(129)),
        ] {
            assert_eq!(persona(input, 1), None);
        }
    }

    #[test]
    fn directory_event_observes_an_atomic_persona_replacement() -> anyhow::Result<()> {
        let dir = std::env::current_exe()?
            .parent()
            .unwrap()
            .join(format!("Смена профиля {}", std::process::id()));
        std::fs::create_dir(&dir)?;
        let profile = super::super::tests::Profile(dir);
        let file = profile.0.join("loginusers.vdf");
        std::fs::write(&file, USERS)?;
        let changes = Changes::watch(&profile.0).unwrap();
        assert!(!ended(changes.0));
        lm_io::write_atomic(&file, USERS.replace("First", "Updated").as_bytes())?;
        // SAFETY: the notification belongs to this test and remains open.
        assert_eq!(unsafe { WaitForSingleObject(changes.0, 3000) }, 0);
        assert_eq!(
            persona(&std::fs::read_to_string(file)?, 1).as_deref(),
            Some("Updated")
        );
        Ok(())
    }
}
