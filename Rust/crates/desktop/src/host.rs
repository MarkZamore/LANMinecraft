use crate::{Action, Model, paint::Canvas, scene::Ui};
use std::{
    cell::RefCell,
    fs,
    mem::size_of,
    path::{Path, PathBuf},
    sync::mpsc::{Receiver, Sender},
};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::{Dwm::*, Gdi::*},
        System::{
            Com::*, DataExchange::*, LibraryLoader::GetModuleHandleW, Memory::*,
            Ole::CF_UNICODETEXT,
        },
        UI::{
            Controls::{MARGINS, WM_MOUSELEAVE},
            HiDpi::*,
            Input::{Ime::*, KeyboardAndMouse::*},
            Shell::{Common::COMDLG_FILTERSPEC, *},
            WindowsAndMessaging::*,
        },
    },
    core::{PCWSTR, Result as WinResult, w},
};

const CLASS: PCWSTR = w!("LANMinecraft.Rust.MainWindow");
const SECONDARY: PCWSTR = w!("LANMinecraft.Rust.Notification");
const FINISH: u32 = WM_APP + 13;
const PICK: u32 = WM_APP + 14;
pub(crate) const PREVIEW_READY: u32 = WM_APP + 16;
mod accessibility;
mod popup;
mod secondary;
use secondary::{Child, Role};
struct Host {
    background: Option<crate::paint::Background>,
    popup: Option<popup::Popup>,
    accessibility: Option<accessibility::Session>,
    ui: Ui,
    rx: Receiver<Model>,
    canvas: Option<Canvas>,
    error: Option<String>,
    surrogate: Option<u16>,
    fast: bool,
    ready: bool,
    role: Role,
    children: Vec<Child>,
}
pub fn run(
    initial: Model,
    actions: Sender<Action>,
    updates: Receiver<Model>,
) -> Result<(), String> {
    run_with(
        initial,
        move |action| {
            let _ = actions.send(action);
        },
        updates,
    )
}

/// Deliver actions synchronously on the window thread. The callback should
/// enqueue work and return promptly, without reentering the window procedure.
pub fn run_with(
    initial: Model,
    actions: impl Fn(Action) + Send + Sync + 'static,
    updates: Receiver<Model>,
) -> Result<(), String> {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        CoInitializeEx(None, COINIT_APARTMENTTHREADED)
            .ok()
            .map_err(|err| err.to_string())?;
        let result = window(
            initial,
            crate::Actions(std::sync::Arc::new(actions)),
            updates,
        );
        CoUninitialize();
        result.map_err(|e| e.to_string())
    }
}

fn register(instance: HINSTANCE, main_class: PCWSTR) -> WinResult<()> {
    unsafe {
        // Win32 MAKEINTRESOURCE encodes a 16-bit resource ID, never dereferenced.
        let icon = LoadIconW(Some(instance), PCWSTR(std::ptr::without_provenance(1)))
            .or_else(|_| LoadIconW(Some(instance), PCWSTR(std::ptr::without_provenance(101))))
            .unwrap_or_default();
        for class in [main_class, SECONDARY] {
            let record = WNDCLASSW {
                lpfnWndProc: Some(dispatch),
                hInstance: instance,
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                hIcon: icon,
                lpszClassName: class,
                ..Default::default()
            };
            if RegisterClassW(&record) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
                return Err(windows::core::Error::from_thread());
            }
        }
        Ok(())
    }
}
fn window(initial: Model, tx: crate::Actions, rx: Receiver<Model>) -> WinResult<()> {
    let host = RefCell::new(Host {
        background: crate::paint::Background::start(initial.background),
        popup: None,
        accessibility: None,
        ui: Ui::new(initial, tx),
        rx,
        canvas: None,
        error: None,
        surrogate: None,
        fast: false,
        ready: false,
        role: Role::Main,
        children: vec![],
    });
    unsafe {
        let instance = HINSTANCE(GetModuleHandleW(None)?.0);
        register(instance, CLASS)?;
        let scale = GetDpiForSystem() as f32 / 96.;
        let hwnd = CreateWindowExW(
            WS_EX_APPWINDOW,
            CLASS,
            w!("LANMinecraft"),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            (820. * scale).ceil() as i32,
            (560. * scale).ceil() as i32,
            None,
            None,
            Some(instance),
            None,
        )?;
        // The address stays valid until DestroyWindow returns. The procedure
        // uses try_borrow_mut because Win32 can synchronously reenter it.
        SetWindowLongPtrW(
            hwnd,
            GWLP_USERDATA,
            (&host as *const RefCell<Host>) as isize,
        );
        theme(hwnd);
        host.borrow_mut().preferences();
        let place = host.borrow().ui.model.placement.clone();
        let maximized = restore(hwnd, &place);
        SetTimer(Some(hwnd), 1, 100, None);
        let _ = ShowWindow(
            hwnd,
            if maximized {
                SW_SHOWMAXIMIZED
            } else {
                SW_SHOWNORMAL
            },
        );
        // Present the first invalid region before queued network and timer work.
        let _ = UpdateWindow(hwnd);
        // Deliver models already queued during window creation immediately.
        let _ = PostMessageW(Some(hwnd), WM_TIMER, WPARAM(1), LPARAM(0));
        let mut msg = MSG::default();
        loop {
            let status = GetMessageW(&mut msg, None, 0, 0).0;
            if status <= 0 {
                break;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        if IsWindow(Some(hwnd)).as_bool() {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(hwnd);
        }
        host.borrow_mut().children.clear();
        let _ = UnregisterClassW(SECONDARY, Some(instance));
        let _ = UnregisterClassW(CLASS, Some(instance));
    }
    if let Some(err) = host.into_inner().error {
        return Err(windows::core::Error::new(E_FAIL, err));
    }
    Ok(())
}

fn theme(hwnd: HWND) {
    unsafe {
        let dark: i32 = 1;
        let mica: i32 = 2;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&dark as *const i32).cast(),
            4,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE,
            (&mica as *const i32).cast(),
            4,
        );
        let _ = DwmExtendFrameIntoClientArea(hwnd, &MARGINS::default());
    }
}
fn restore(hwnd: HWND, path: &Path) -> bool {
    let read = || -> Option<(RECT, bool)> {
        if path.as_os_str().is_empty() || fs::metadata(path).ok()?.len() > 4096 {
            return None;
        }
        let v: serde_json::Value = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
        if v["cacheGeneration"] != 1 {
            return None;
        }
        let num = |key: &str| i32::try_from(v[key].as_i64()?).ok();
        let r = RECT {
            left: num("left")?,
            top: num("top")?,
            right: num("right")?,
            bottom: num("bottom")?,
        };
        if r.right <= r.left || r.bottom <= r.top {
            return None;
        }
        Some((r, v["maximized"].as_bool()?))
    };
    unsafe {
        let saved = read();
        let mut bounds = RECT::default();
        let _ = GetWindowRect(hwnd, &mut bounds);
        if let Some((r, _)) = saved {
            bounds = r;
        }
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let monitor = MonitorFromRect(&bounds, MONITOR_DEFAULTTONEAREST);
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return false;
        }
        let area = info.rcWork;
        let mut dpi = GetDpiForWindow(hwnd);
        let mut other = dpi;
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut other);
        let size = |v: i32| ((v as f64 * dpi as f64 / 96.).ceil()) as i32;
        let width = bounds
            .right
            .saturating_sub(bounds.left)
            .max(size(820))
            .min(area.right - area.left);
        let height = bounds
            .bottom
            .saturating_sub(bounds.top)
            .max(size(560))
            .min(area.bottom - area.top);
        let x = if saved.is_none() {
            area.left + (area.right - area.left - width) / 2
        } else {
            bounds
                .left
                .saturating_add(area.left - info.rcMonitor.left)
                .clamp(area.left, area.right - width)
        };
        let y = if saved.is_none() {
            area.top + (area.bottom - area.top - height) / 2
        } else {
            bounds
                .top
                .saturating_add(area.top - info.rcMonitor.top)
                .clamp(area.top, area.bottom - height)
        };
        let _ = SetWindowPos(
            hwnd,
            None,
            x,
            y,
            width,
            height,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
        saved.is_some_and(|(_, max)| max)
    }
}
fn save(hwnd: HWND, path: &Path) {
    if path.as_os_str().is_empty() {
        return;
    }
    let mut p = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    let maximized;
    unsafe {
        if GetWindowPlacement(hwnd, &mut p).is_err() {
            return;
        }
        maximized = p.showCmd == SW_SHOWMAXIMIZED.0 as u32
            || (IsIconic(hwnd).as_bool() && p.flags.0 & WPF_RESTORETOMAXIMIZED.0 != 0);
        if !maximized && !IsIconic(hwnd).as_bool() {
            let mut screen = RECT::default();
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetWindowRect(hwnd, &mut screen).is_ok()
                && GetMonitorInfoW(
                    MonitorFromRect(&screen, MONITOR_DEFAULTTONEAREST),
                    &mut info,
                )
                .as_bool()
            {
                let dx = info.rcMonitor.left - info.rcWork.left;
                let dy = info.rcMonitor.top - info.rcWork.top;
                p.rcNormalPosition = RECT {
                    left: screen.left + dx,
                    right: screen.right + dx,
                    top: screen.top + dy,
                    bottom: screen.bottom + dy,
                };
            }
        }
    }
    let r = p.rcNormalPosition;
    let data = serde_json::json!({"cacheGeneration":1,"left":r.left,"top":r.top,
        "right":r.right,"bottom":r.bottom,"maximized":maximized})
    .to_string();
    if fs::read_to_string(path).ok().as_ref() == Some(&data) {
        return;
    }
    let temp = path.with_extension(format!("{}.tmp", std::process::id()));
    if let Ok(mut file) = fs::File::create_new(&temp) {
        use std::io::Write;
        let success = file
            .write_all(data.as_bytes())
            .and_then(|()| file.sync_all())
            .is_ok();
        drop(file);
        if !success || fs::rename(&temp, path).is_err() {
            let _ = fs::remove_file(temp);
        }
    }
}
fn choose_skin(hwnd: HWND) -> WinResult<PathBuf> {
    unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        dialog.SetOptions(
            dialog.GetOptions()?
                | FOS_FORCEFILESYSTEM
                | FOS_FILEMUSTEXIST
                | FOS_PATHMUSTEXIST
                | FOS_DONTADDTORECENT
                | FOS_NOCHANGEDIR,
        )?;
        dialog.SetFileTypes(&[COMDLG_FILTERSPEC {
            pszName: w!("PNG (*.png)"),
            pszSpec: w!("*.png"),
        }])?;
        dialog.SetTitle(w!("Выберите скин Minecraft"))?;
        dialog.Show(Some(hwnd))?;
        let raw = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let path = raw.to_string();
        CoTaskMemFree(Some(raw.0.cast()));
        Ok(PathBuf::from(
            path.map_err(|_| windows::core::Error::from(E_INVALIDARG))?,
        ))
    }
}

fn clipboard(hwnd: HWND, write: Option<&str>, private: bool) -> Option<String> {
    unsafe {
        OpenClipboard(Some(hwnd)).ok()?;
        let result = (|| {
            let format = CF_UNICODETEXT.0 as u32;
            if let Some(text) = write {
                if private {
                    // Tell Windows not to add credentials to clipboard history
                    // or sync them to other devices. Fail closed on error.
                    let flag = RegisterClipboardFormatW(w!(
                        "ExcludeClipboardContentFromMonitorProcessing"
                    ));
                    if flag == 0 {
                        return None;
                    }
                    let marker = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, 4).ok()?;
                    if EmptyClipboard().is_err()
                        || SetClipboardData(flag, Some(HANDLE(marker.0))).is_err()
                    {
                        let _ = GlobalFree(Some(marker));
                        return None;
                    }
                }
                let data: Vec<_> = text.encode_utf16().chain([0]).collect();
                let memory = GlobalAlloc(GMEM_MOVEABLE, data.len() * 2).ok()?;
                let target = GlobalLock(memory) as *mut u16;
                if target.is_null() {
                    let _ = GlobalFree(Some(memory));
                    return None;
                }
                std::ptr::copy_nonoverlapping(data.as_ptr(), target, data.len());
                let _ = GlobalUnlock(memory);
                if (!private && EmptyClipboard().is_err())
                    || SetClipboardData(format, Some(HANDLE(memory.0))).is_err()
                {
                    let _ = GlobalFree(Some(memory));
                    return None;
                }
                return Some(String::new());
            }
            let memory = HGLOBAL(GetClipboardData(format).ok()?.0);
            let count = (GlobalSize(memory) / 2).min(4002);
            let source = GlobalLock(memory) as *const u16;
            if source.is_null() {
                return None;
            }
            let data = std::slice::from_raw_parts(source, count);
            let text = data
                .iter()
                .position(|v| *v == 0)
                .map(|n| String::from_utf16_lossy(&data[..n]));
            let _ = GlobalUnlock(memory);
            text
        })();
        let _ = CloseClipboard();
        result
    }
}
impl Host {
    fn preferences(&mut self) {
        unsafe {
            let mut animation = windows::core::BOOL::from(true);
            let _ = SystemParametersInfoW(
                SPI_GETCLIENTAREAANIMATION,
                0,
                Some((&mut animation as *mut windows::core::BOOL).cast()),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            );
            self.ui.motion = animation.as_bool();
        }
        if let Ok(c) = windows::UI::ViewManagement::UISettings::new()
            .and_then(|s| s.GetColorValue(windows::UI::ViewManagement::UIColorType::AccentLight2))
        {
            self.ui.accent = u32::from_be_bytes([c.A, c.R, c.G, c.B]);
        }
    }
    fn paint(&mut self, hwnd: HWND, scale: f32) -> WinResult<()> {
        let mut r = RECT::default();
        unsafe {
            GetClientRect(hwnd, &mut r)?;
        }
        if r.right <= 0 || r.bottom <= 0 {
            return Ok(());
        }
        let (w, h) = (r.right as u32, r.bottom as u32);
        if let Some(canvas) = &mut self.canvas {
            if scale.max(2.) != canvas.scale.max(2.) {
                self.ui.reset_previews = true;
            }
            canvas.resize(w, h, scale)?;
        } else {
            self.canvas = Some(Canvas::main_window(
                hwnd,
                w,
                h,
                scale,
                self.ui.model.background,
                self.background.take(),
            )?);
            self.ui.reset_previews = true;
        }
        if let Some(canvas) = &mut self.canvas {
            if self.role == Role::Main && self.ui.reset_previews {
                canvas.prime_window(&self.ui.model.library, w as f32 / scale, h as f32 / scale);
                self.ui.reset_previews = false;
            }
            if self.role == Role::Main {
                canvas.library_frames(self.ui.catalog_visible());
                canvas.reset_waiting();
                self.ui.draw(canvas, w as f32 / scale, h as f32 / scale);
            } else {
                self.ui
                    .draw_secondary(canvas, w as f32 / scale, h as f32 / scale);
            }
            canvas.end()?;
            if self.role == Role::Main && self.draw_list(hwnd, scale).is_err() {
                self.popup = None;
                self.draw_list(hwnd, scale)?;
            }
            if let Some(session) = &self.accessibility {
                session.refresh(&self.ui, scale);
            }
            if self.role == Role::Main
                && unsafe { IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool() }
            {
                self.ui.presented();
            }
            if !self.ready && self.role == Role::Main {
                self.ready = true;
                self.ui.tx.send(Action::Ready);
            }
        }
        Ok(())
    }
}

unsafe extern "system" fn dispatch(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<Host>;
        if ptr.is_null() {
            // The non-activating dropdown owns no Host. Windows may send
            // wheel input to the hovered HWND despite mouse capture.
            if msg == WM_MOUSEWHEEL
                && GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TRANSPARENT.0 != 0
                && let Ok(owner) = GetWindow(hwnd, GW_OWNER)
                && GetWindowLongPtrW(owner, GWLP_USERDATA) != 0
            {
                // WM_MOUSEWHEEL already carries screen coordinates.
                return SendMessageW(owner, msg, Some(w), Some(l));
            }
            return DefWindowProcW(hwnd, msg, w, l);
        }
        if msg == WM_DESTROY {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            if let Ok(mut host) = (*ptr).try_borrow_mut() {
                host.popup.take();
                host.accessibility.take();
            }
            if let Ok(host) = (*ptr).try_borrow() {
                if host.role == Role::Main {
                    PostQuitMessage(0);
                } else if let Role::Dialog(parent) = host.role {
                    let _ = EnableWindow(parent, true);
                }
            }
            return LRESULT(0);
        }
        if msg == FINISH {
            let _ = DestroyWindow(hwnd);
            return LRESULT(0);
        }
        if msg == PICK {
            let tx = (*ptr).borrow().ui.tx.clone();
            match choose_skin(hwnd) {
                Ok(path) => {
                    tx.send(Action::SelectSkin(path));
                }
                Err(error) if error.code() == ERROR_CANCELLED.to_hresult() => {}
                Err(error) => {
                    let text =
                        windows::core::HSTRING::from(format!("Не удалось выбрать скин. {error}"));
                    let _ =
                        MessageBoxW(Some(hwnd), &text, w!("LANMinecraft"), MB_OK | MB_ICONERROR);
                }
            }
            return LRESULT(0);
        }
        let Ok(mut app) = (*ptr).try_borrow_mut() else {
            return DefWindowProcW(hwnd, msg, w, l);
        };
        let scale = GetDpiForWindow(hwnd).max(96) as f32 / 96.;
        let (x, y) = (
            (l.0 as i16) as f32 / scale,
            ((l.0 >> 16) as i16) as f32 / scale,
        );
        let mut redraw = true;
        match msg {
            WM_GETOBJECT if accessibility::requested(l) => {
                let provider = app.provider(hwnd, scale);
                drop(app);
                return accessibility::respond(hwnd, w, l, &provider);
            }
            accessibility::ACTION => {
                if let Some(item) = app.accessibility.as_ref().and_then(|s| s.action(w)) {
                    let _ = SetFocus(Some(hwnd));
                    app.ui.accessible_action(&item, l.0 != 0);
                }
            }
            WM_ERASEBKGND => return LRESULT(1),
            WM_GETMINMAXINFO if app.role == Role::Main => {
                let limits = &mut *(l.0 as *mut MINMAXINFO);
                limits.ptMinTrackSize = POINT {
                    x: (820. * scale).ceil() as i32,
                    y: (560. * scale).ceil() as i32,
                };
                return LRESULT(0);
            }
            WM_DPICHANGED => {
                let b = *(l.0 as *const RECT);
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    b.left,
                    b.top,
                    b.right - b.left,
                    b.bottom - b.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            WM_SETTINGCHANGE | WM_THEMECHANGED => {
                theme(hwnd);
                app.preferences();
            }
            WM_SIZE => {}
            WM_MOVE if app.ui.list_open() => {}
            WM_RBUTTONDOWN | WM_MBUTTONDOWN if app.ui.list_open() => app.ui.deactivate(),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let _ = BeginPaint(hwnd, &mut ps);
                if let Err(e) = app.paint(hwnd, scale) {
                    app.canvas = None;
                    if let Err(retry) = app.paint(hwnd, scale) {
                        app.error = Some(format!("Direct2D: {e}, {retry}"));
                        app.ui.close = true;
                    }
                }
                let _ = EndPaint(hwnd, &ps);
                redraw = false;
            }
            PREVIEW_READY => {
                redraw = false;
                if let Some(canvas) = &mut app.canvas {
                    match canvas.publish() {
                        Ok(changed) => {
                            redraw =
                                changed && canvas.waiting_for_visible() && app.ui.catalog_visible()
                        }
                        Err(_) => {
                            app.canvas = None;
                            redraw = true;
                        }
                    }
                }
            }
            WM_TIMER => {
                redraw = !IsIconic(hwnd).as_bool() && app.ui.tick();
                // WM_TIMER has lower priority than input. Import at most a
                // short slice of completed previews before returning to Win32.
                let mut pending = false;
                if let Some(canvas) = &mut app.canvas
                    && canvas.publishing()
                {
                    match canvas.publish() {
                        Ok(changed) => {
                            redraw |=
                                changed && canvas.waiting_for_visible() && app.ui.catalog_visible();
                        }
                        Err(_) => {
                            app.canvas = None;
                            redraw = true;
                        }
                    }
                    pending = app.canvas.as_ref().is_some_and(Canvas::publishing);
                }
                let fast = pending
                    || redraw
                    || app.ui.awaiting_initial_cards()
                    || app.role == Role::Toast && app.ui.toast_phase().0 < 1.;
                if fast != app.fast {
                    app.fast = fast;
                    SetTimer(Some(hwnd), 1, if fast { 16 } else { 100 }, None);
                }
                if app.role == Role::Toast {
                    let (alpha, _) = app.ui.toast_phase();
                    let _ = SetLayeredWindowAttributes(
                        hwnd,
                        COLORREF(0),
                        (alpha * 255.) as u8,
                        LWA_ALPHA,
                    );
                }
                if app.role == Role::Main {
                    app.sync_children(hwnd);
                }
                while app.role == Role::Main {
                    let next = match app.rx.try_recv() {
                        Ok(next) => next,
                        Err(std::sync::mpsc::TryRecvError::Empty) => break,
                        Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                            app.ui.close = true;
                            break;
                        }
                    };
                    if !std::ptr::eq(app.ui.model.background, next.background) {
                        app.background = None;
                        app.canvas = None;
                    }
                    app.ui.update(next);
                    redraw = true;
                    app.sync_children(hwnd);
                }
            }
            WM_ACTIVATE if w.0 & 0xffff == 0 => app.ui.deactivate(),
            WM_KILLFOCUS => {
                app.surrogate = None;
                drop(app);
                return DefWindowProcW(hwnd, msg, w, l);
            }
            WM_CANCELMODE | WM_CAPTURECHANGED => app.ui.deactivate(),
            WM_MOUSELEAVE => redraw = app.ui.pointer(-1., -1.),
            WM_MOUSEMOVE => {
                let mut request = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                let _ = TrackMouseEvent(&mut request);
                redraw = app.ui.pointer(x, y);
                let cursor = if app.ui.hover_text() {
                    IDC_IBEAM
                } else if app.ui.hover_link() {
                    IDC_HAND
                } else {
                    IDC_ARROW
                };
                if let Ok(cursor) = LoadCursorW(None, cursor) {
                    SetCursor(Some(cursor));
                }
            }
            WM_LBUTTONDOWN => {
                SetCapture(hwnd);
                app.ui.mouse(x, y, true);
            }
            WM_LBUTTONUP => {
                app.ui.mouse(x, y, false);
                if !app.ui.list_open() && GetCapture() == hwnd {
                    let _ = ReleaseCapture();
                }
            }
            WM_MOUSEWHEEL => {
                let mut p = POINT {
                    x: l.0 as i16 as i32,
                    y: (l.0 >> 16) as i16 as i32,
                };
                let _ = ScreenToClient(hwnd, &mut p);
                app.ui.wheel(
                    p.x as f32 / scale,
                    p.y as f32 / scale,
                    (w.0 >> 16) as i16 as f32 / 120.,
                );
            }
            WM_SYSKEYDOWN if w.0 != 38 && w.0 != 40 => return DefWindowProcW(hwnd, msg, w, l),
            WM_SYSKEYDOWN | WM_KEYDOWN => {
                let held = |key: VIRTUAL_KEY| GetKeyState(i32::from(key.0)) < 0;
                let ctrl = held(VK_CONTROL);
                match w.0 {
                    86 if ctrl => {
                        if let Some(text) = clipboard(hwnd, None, false) {
                            app.ui.input(&text.replace("\r\n", "\n"));
                        }
                    }
                    67 | 88 if ctrl => {
                        if let Some(text) = app.ui.selected_text()
                            && clipboard(hwnd, Some(text), false).is_some()
                            && w.0 == 88
                        {
                            app.ui.input("");
                        }
                    }
                    _ => app.ui.key(w.0 as u32, held(VK_SHIFT), ctrl, held(VK_MENU)),
                }
            }
            WM_IME_STARTCOMPOSITION | WM_IME_COMPOSITION => {
                let caret = app.ui.composition_anchor();
                drop(app);
                if let Some(caret) = caret {
                    let context = ImmGetContext(hwnd);
                    if !context.0.is_null() {
                        let x = (caret.x * scale).round() as i32;
                        let _ = ImmSetCompositionWindow(
                            context,
                            &COMPOSITIONFORM {
                                dwStyle: CFS_POINT,
                                ptCurrentPos: POINT {
                                    x,
                                    y: (caret.y * scale).round() as i32,
                                },
                                ..Default::default()
                            },
                        );
                        let _ = ImmSetCandidateWindow(
                            context,
                            &CANDIDATEFORM {
                                dwStyle: CFS_CANDIDATEPOS,
                                ptCurrentPos: POINT {
                                    x,
                                    y: (caret.bottom() * scale).round() as i32,
                                },
                                ..Default::default()
                            },
                        );
                        let _ = ImmReleaseContext(hwnd, context);
                    }
                }
                // The default IME window owns composition and emits committed
                // UTF-16 through WM_IME_CHAR -> WM_CHAR exactly once.
                return DefWindowProcW(hwnd, msg, w, l);
            }
            WM_CHAR => {
                let ch = w.0 as u16;
                let previous = app.surrogate.take();
                if (0xd800..=0xdbff).contains(&ch) {
                    app.surrogate = Some(ch);
                } else if ch >= 32 && ch != 127 {
                    let text = if let Some(hi) = previous
                        && (0xdc00..=0xdfff).contains(&ch)
                    {
                        String::from_utf16(&[hi, ch])
                    } else {
                        String::from_utf16(&[ch])
                    };
                    if let Ok(text) = text {
                        app.ui.input(&text);
                    }
                }
            }
            WM_CLOSE if app.role == Role::Toast => app.ui.close = true,
            WM_CLOSE => app.ui.request_close(),
            _ => {
                drop(app);
                return DefWindowProcW(hwnd, msg, w, l);
            }
        }
        app.ui
            .copy_network_value(|value| clipboard(hwnd, Some(value), true).is_some());
        if !app.ui.list_open() {
            app.popup.take();
        }
        if matches!(
            msg,
            WM_MOUSEWHEEL | WM_LBUTTONUP | WM_KEYDOWN | WM_SYSKEYDOWN
        ) && !app.fast
        {
            app.ui.step_soon();
            app.fast = true;
            SetTimer(Some(hwnd), 1, 16, None);
        }
        if app.ui.close
            || match app.role {
                Role::Toast => app.ui.toast.is_none(),
                Role::Dialog(_) => app.ui.notice.is_none(),
                Role::Main => false,
            }
        {
            if app.role == Role::Main {
                save(hwnd, &app.ui.model.placement);
                app.children.clear();
            }
            let _ = PostMessageW(Some(hwnd), FINISH, WPARAM(0), LPARAM(0));
        } else if std::mem::take(&mut app.ui.pick_skin) {
            let _ = PostMessageW(Some(hwnd), PICK, WPARAM(0), LPARAM(0));
        }
        if redraw {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
        LRESULT(0)
    }
}
