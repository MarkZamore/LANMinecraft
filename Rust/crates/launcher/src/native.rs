use anyhow::{Result, ensure};
#[cfg(all(test, feature = "desktop"))]
mod instance_test;
use std::{
    io,
    ptr::null_mut,
    thread,
    time::{Duration, Instant},
};
use windows_sys::{
    Win32::{Foundation::*, System::Threading::*, UI::WindowsAndMessaging::*},
    core::w,
};
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}
fn message(text: &str, style: u32) -> i32 {
    // SAFETY: fixed title and terminated message live through the modal call.
    unsafe { MessageBoxW(null_mut(), wide(text).as_ptr(), w!("LANMinecraft"), style) }
}
pub fn error(text: &str) {
    message(text, MB_OK | MB_ICONERROR);
}

/// Resolve the delayed imports from System32 before starting any UI code.
/// Keep the loader references for the lifetime of this process.
#[cfg(feature = "desktop")]
pub fn prepare_ui_imports() -> Result<()> {
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
    };
    let imports: &[(&str, &[&std::ffi::CStr])] = &[
        ("d2d1.dll", &[c"D2D1CreateFactory"]),
        ("dwrite.dll", &[c"DWriteCreateFactory"]),
        ("dxgi.dll", &[c"CreateDXGIFactory1"]),
        ("shell32.dll", &[c"ShellExecuteW"]),
        (
            "dwmapi.dll",
            &[c"DwmSetWindowAttribute", c"DwmExtendFrameIntoClientArea"],
        ),
        (
            "uiautomationcore.dll",
            &[
                c"UiaClientsAreListening",
                c"UiaRaiseAutomationEvent",
                c"UiaHostProviderFromHwnd",
                c"UiaDisconnectProvider",
                c"UiaReturnRawElementProvider",
                c"UiaRaiseStructureChangedEvent",
            ],
        ),
    ];
    for &(dll, functions) in imports {
        // SAFETY: only fixed system names, terminated strings, no unloaded handles.
        let module =
            unsafe { LoadLibraryExW(wide(dll).as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
        ensure!(!module.is_null(), "{dll}: {}", io::Error::last_os_error());
        for function in functions {
            // SAFETY: the module is retained and function is a static C string.
            ensure!(
                unsafe { GetProcAddress(module, function.as_ptr().cast()) }.is_some(),
                "{dll}: {function:?}"
            );
        }
    }
    Ok(())
}

struct Handle(HANDLE);
impl Handle {
    fn new(raw: HANDLE) -> Result<Self> {
        if raw.is_null() {
            return Err(io::Error::last_os_error().into());
        }
        Ok(Self(raw))
    }
}
impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: each owned handle is uniquely closed here.
        unsafe {
            CloseHandle(self.0);
        }
    }
}
pub struct SingleInstance {
    _mutex: Handle,
    signal: Handle,
    stop: Handle,
    listener: Option<thread::JoinHandle<()>>,
}
impl SingleInstance {
    pub fn acquire() -> Result<Option<Self>> {
        let start = Instant::now();
        // SAFETY: all object names are static. The stop event and signal stay
        // open until the listener joins, including during error unwinding.
        unsafe {
            let signal = Handle::new(CreateEventW(
                null_mut(),
                0,
                0,
                w!("Local\\LANMinecraft.ShowWindow"),
            ))?;
            loop {
                let mutex = Handle::new(CreateMutexW(
                    null_mut(),
                    0,
                    w!("Local\\LANMinecraft.SingleInstance"),
                ))?;
                if GetLastError() != ERROR_ALREADY_EXISTS {
                    let stop = Handle::new(CreateEventW(null_mut(), 1, 0, null_mut()))?;
                    let handles = [stop.0 as usize, signal.0 as usize];
                    let listener = thread::Builder::new()
                        .name("single-instance".into())
                        .spawn(move || {
                            let handles = handles.map(|v| v as HANDLE);
                            while WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE)
                                == WAIT_OBJECT_0 + 1
                            {
                                let hwnd =
                                    FindWindowW(w!("LANMinecraft.Rust.MainWindow"), null_mut());
                                let mut pid = 0;
                                if !hwnd.is_null()
                                    && GetWindowThreadProcessId(hwnd, &mut pid) != 0
                                    && pid == std::process::id()
                                {
                                    if IsIconic(hwnd) != 0 {
                                        ShowWindowAsync(hwnd, SW_RESTORE);
                                    }
                                    SetForegroundWindow(hwnd);
                                }
                            }
                        })?;
                    return Ok(Some(Self {
                        _mutex: mutex,
                        signal,
                        stop,
                        listener: Some(listener),
                    }));
                }
                drop(mutex);
                if start.elapsed() >= Duration::from_millis(500) {
                    ensure!(
                        SetEvent(signal.0) != 0,
                        "Не удалось открыть уже запущенное окно"
                    );
                    return Ok(None);
                }
                thread::sleep(Duration::from_millis(50));
            }
        }
    }
}
impl Drop for SingleInstance {
    fn drop(&mut self) {
        // SAFETY: event and mutex remain owned until after the thread exits.
        unsafe {
            SetEvent(self.stop.0);
        }
        if let Some(t) = self.listener.take() {
            let _ = t.join();
        }
        let _ = &self.signal;
    }
}
#[cfg(feature = "desktop")]
pub fn open_link(url: &str) -> Result<()> {
    ensure!(
        url.starts_with("https://") && !url.contains(['\r', '\n', '\0', '"']),
        "Недопустимый адрес"
    );
    // SAFETY: pass the validated URL as a document, never a command.
    let status = unsafe {
        windows_sys::Win32::UI::Shell::ShellExecuteW(
            null_mut(),
            w!("open"),
            wide(url).as_ptr(),
            null_mut(),
            null_mut(),
            SW_SHOWNORMAL,
        )
    };
    ensure!(status as usize > 32, "Не удалось открыть ссылку");
    Ok(())
}
