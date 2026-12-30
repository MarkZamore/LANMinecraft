//! Native first-run window. Only the UI thread owns HWNDs and GDI resources.
//! A warm, verified cache never creates or registers a window.
use crate::{
    Cancelled, Prepared, Progress,
    cache::{TransferFailure, cancel_partial},
    native::{check, wide},
    prepare,
};
use anyhow::{Context, Result, ensure};
use std::{
    cell::Cell,
    io,
    mem::size_of,
    os::windows::io::AsRawHandle,
    path::Path,
    ptr::{null, null_mut},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use windows_sys::{
    Win32::{
        Foundation::*,
        Graphics::{
            Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute},
            Gdi::*,
        },
        System::{
            LibraryLoader::GetModuleHandleW,
            SystemServices::{SS_LEFT, SS_OWNERDRAW},
        },
        UI::{
            Controls::{DRAWITEMSTRUCT, ODS_DISABLED, ODS_FOCUS, ODS_SELECTED},
            HiDpi::*,
            Input::KeyboardAndMouse::{EnableWindow, SetFocus, VK_ESCAPE, VK_RETURN},
            WindowsAndMessaging::*,
        },
    },
    core::w,
};

const CANVAS: u32 = 0x202020;
const SURFACE: u32 = 0x191919;
const TEXT: u32 = 0xffffff;
const MUTED: u32 = 0xc5c5c5;
const PRIMARY: u32 = 0x80b547;
const STYLE: u32 = WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN;
const HEADING: i32 = 1101;
const STAGE: i32 = 1102;
const METRICS: i32 = 1103;
const TRACK: i32 = 1104;
const CLASS: *const u16 = w!("LANMinecraft.BootstrapPreparation");
const CHECKING: Progress = Progress {
    stage: "Проверяем необходимые файлы",
    downloaded: 0,
    total: 0,
};

fn failure_text(error: &anyhow::Error) -> Option<&'static str> {
    let code = error
        .downcast_ref::<io::Error>()
        .and_then(io::Error::raw_os_error);
    match code {
        Some(112 | 39) => {
            Some("Недостаточно места для файлов лаунчера. Освободите место и повторите попытку.")
        }
        Some(5 | 32) => Some("Нет доступа к файлам лаунчера. Проверьте папку и повторите попытку."),
        Some(33 | 29 | 30 | 21 | 1117) => {
            Some("Не удалось загрузить файлы. Проверьте интернет и повторите попытку.")
        }
        _ if error.is::<TransferFailure>() => {
            Some("Не удалось загрузить файлы. Проверьте интернет и повторите попытку.")
        }
        _ => None,
    }
}

fn amount(bytes: f64) -> String {
    if bytes >= 1048576.0 {
        format!("{:.1} МБ", bytes / 1048576.0).replace('.', ",")
    } else {
        format!("{:.0} КБ", bytes / 1024.0)
    }
}

struct Meter {
    stage: &'static str,
    at: Instant,
    last: u64,
    speed: f64,
}
impl Meter {
    fn new() -> Self {
        Self {
            stage: "",
            at: Instant::now(),
            last: 0,
            speed: 0.0,
        }
    }
    fn sample(&mut self, p: Progress, paused: bool) -> (i32, String) {
        let elapsed = self.at.elapsed();
        if self.stage != p.stage || p.downloaded < self.last || paused {
            self.stage = p.stage;
            self.last = p.downloaded;
            self.speed = 0.0;
            self.at = Instant::now();
        } else if elapsed >= Duration::from_millis(250) {
            let measured = (p.downloaded - self.last) as f64 / elapsed.as_secs_f64();
            self.speed = if self.speed == 0.0 {
                measured
            } else {
                self.speed * 0.65 + measured * 0.35
            };
            self.last = p.downloaded;
            self.at = Instant::now();
        }
        if p.total == 0 {
            return (-1, String::new());
        }
        let percent = (p.downloaded.saturating_mul(100) / p.total).min(100) as i32;
        (
            percent,
            format!(
                "{percent}% · {} / {} · {}/с",
                amount(p.downloaded as f64),
                amount(p.total as f64),
                amount(self.speed)
            ),
        )
    }
}

fn scale(dpi: u32, value: i32) -> i32 {
    ((dpi as i64 * value as i64 + 48) / 96) as i32
}

struct State {
    window: HWND,
    canvas: HBRUSH,
    dpi: Cell<u32>,
    font: Cell<HFONT>,
    heading: Cell<HFONT>,
    percent: Cell<i32>,
    cancel: Arc<AtomicBool>,
    retry: Cell<bool>,
    failed: Cell<bool>,
    resizing: Cell<bool>,
}
impl State {
    fn child(&self, id: i32) -> HWND {
        // SAFETY: the parent stays alive for all child operations.
        unsafe { GetDlgItem(self.window, id) }
    }
    fn size(&self) -> (i32, i32) {
        // SAFETY: query the actual frame style and calculate outer bounds.
        unsafe {
            let mut r = RECT {
                right: scale(self.dpi.get(), 336),
                bottom: scale(self.dpi.get(), 200),
                ..Default::default()
            };
            AdjustWindowRectExForDpi(
                &mut r,
                STYLE,
                0,
                GetWindowLongPtrW(self.window, GWL_EXSTYLE) as u32,
                self.dpi.get(),
            );
            (r.right - r.left, r.bottom - r.top)
        }
    }
    fn fonts(&self) {
        // SAFETY: the window retains both HFONTs until they have been
        // replaced in all children. 600 has its own Windows family name.
        unsafe {
            let new_font = |points, weight, family| {
                CreateFontW(
                    -scale(self.dpi.get(), points),
                    0,
                    0,
                    0,
                    weight,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET as u32,
                    OUT_DEFAULT_PRECIS as u32,
                    CLIP_DEFAULT_PRECIS as u32,
                    CLEARTYPE_QUALITY as u32,
                    DEFAULT_PITCH as u32,
                    family,
                )
            };
            let a = self.font.replace(new_font(14, 400, w!("Roboto")));
            let b = self
                .heading
                .replace(new_font(18, 600, w!("Roboto SemiBold")));
            for id in [HEADING, STAGE, METRICS, TRACK, IDCANCEL, IDRETRY] {
                let font = if id == HEADING {
                    self.heading.get()
                } else {
                    self.font.get()
                };
                SendMessageW(self.child(id), WM_SETFONT, font as usize, 0);
            }
            for f in [a, b] {
                if !f.is_null() {
                    DeleteObject(f);
                }
            }
        }
    }
    fn layout(&self) {
        if self.resizing.get() {
            return;
        }
        let s = |v| scale(self.dpi.get(), v);
        // SAFETY: all children were created under the same window and
        // belong to the current thread. No redraw until layout completes.
        unsafe {
            let mut r = RECT::default();
            GetClientRect(self.window, &mut r);
            let edge = s(16);
            let width = (r.right - 2 * edge).max(1);
            let bottom = r.bottom - edge - s(36);
            let mut batch = BeginDeferWindowPos(6);
            for (id, x, y, w, h) in [
                (HEADING, edge, s(16), width, s(28)),
                (STAGE, edge, s(48), width, s(40)),
                (METRICS, edge, s(96), width, s(20)),
                (TRACK, edge, s(128), width, s(8)),
                (IDCANCEL, r.right - edge - s(112), bottom, s(112), s(36)),
                (
                    IDRETRY,
                    r.right - edge - 2 * s(112) - s(8),
                    bottom,
                    s(112),
                    s(36),
                ),
            ] {
                if batch.is_null() {
                    return;
                }
                batch = DeferWindowPos(
                    batch,
                    self.child(id),
                    null_mut(),
                    x,
                    y,
                    w,
                    h,
                    SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOREDRAW,
                );
            }
            if !batch.is_null() {
                EndDeferWindowPos(batch);
            }
            RedrawWindow(
                self.window,
                null(),
                null_mut(),
                RDW_INVALIDATE | RDW_ALLCHILDREN,
            );
        }
    }
    fn draw(&self, item: &DRAWITEMSTRUCT) {
        // SAFETY: owner-draw DC and rectangle remain valid while handling
        // this WM_DRAWITEM. Restore the previous font before returning.
        unsafe {
            let dc = item.hDC;
            let fill = |color, r: &RECT| {
                SetDCBrushColor(dc, color);
                FillRect(dc, r, GetStockObject(DC_BRUSH));
            };
            let mut rect = item.rcItem;
            if item.CtlID == TRACK as u32 {
                fill(SURFACE, &rect);
                if self.percent.get() > 0 {
                    rect.right = rect.left + (rect.right - rect.left) * self.percent.get() / 100;
                    fill(PRIMARY, &rect);
                }
                return;
            }
            let primary = item.CtlID == IDRETRY as u32;
            let focus = item.itemState & (ODS_SELECTED | ODS_FOCUS) != 0;
            fill(
                if primary {
                    PRIMARY
                } else if focus {
                    0x303030
                } else {
                    SURFACE
                },
                &rect,
            );
            SetBkMode(dc, TRANSPARENT as i32);
            SetTextColor(
                dc,
                if item.itemState & ODS_DISABLED != 0 {
                    MUTED
                } else if primary {
                    0
                } else {
                    TEXT
                },
            );
            let previous = SelectObject(dc, self.font.get());
            rect.left += scale(self.dpi.get(), 8);
            rect.right -= scale(self.dpi.get(), 8);
            DrawTextW(
                dc,
                if primary {
                    w!("Повторить")
                } else {
                    w!("Отмена")
                },
                -1,
                &mut rect,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            SelectObject(dc, previous);
        }
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    // SAFETY: GWLP_USERDATA points to a stable State allocation between
    // creation of all children and destruction on the owning UI thread.
    // Mutable callback state is stored in Cells for reentrant Win32 calls.
    unsafe {
        let Some(state) = (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const State).as_ref() else {
            return DefWindowProcW(hwnd, msg, w, l);
        };
        match msg {
            WM_CLOSE => {
                state.cancel.store(true, Ordering::Release);
                0
            }
            WM_COMMAND if (w & 0xffff) == IDCANCEL as usize => {
                state.cancel.store(true, Ordering::Release);
                0
            }
            WM_COMMAND if (w & 0xffff) == IDRETRY as usize => {
                state.retry.set(state.failed.get());
                0
            }
            WM_KEYDOWN if w == VK_ESCAPE as usize => {
                state.cancel.store(true, Ordering::Release);
                0
            }
            WM_KEYDOWN if w == VK_RETURN as usize => {
                state.retry.set(state.failed.get());
                0
            }
            WM_SIZE => {
                state.layout();
                0
            }
            WM_DPICHANGED if l != 0 => {
                let dpi = (w & 0xffff) as u32;
                state.dpi.set(if dpi == 0 { 96 } else { dpi });
                let r = &*(l as *const RECT);
                let (width, height) = state.size();
                state.resizing.set(true);
                SetWindowPos(
                    hwnd,
                    null_mut(),
                    r.left,
                    r.top,
                    width.max(r.right - r.left),
                    height.max(r.bottom - r.top),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                state.fonts();
                state.resizing.set(false);
                state.layout();
                0
            }
            WM_GETMINMAXINFO if l != 0 => {
                let (x, y) = state.size();
                (*(l as *mut MINMAXINFO)).ptMinTrackSize = POINT { x, y };
                0
            }
            WM_WINDOWPOSCHANGING if l != 0 => {
                let pos = &mut *(l as *mut WINDOWPOS);
                if pos.flags & SWP_NOSIZE == 0 {
                    let (x, y) = state.size();
                    pos.cx = pos.cx.max(x);
                    pos.cy = pos.cy.max(y);
                }
                DefWindowProcW(hwnd, msg, w, l)
            }
            WM_CTLCOLORSTATIC => {
                SetBkColor(w as HDC, CANVAS);
                SetTextColor(
                    w as HDC,
                    if GetDlgCtrlID(l as HWND) == METRICS {
                        MUTED
                    } else {
                        TEXT
                    },
                );
                state.canvas as isize
            }
            WM_ERASEBKGND => 1,
            WM_PAINT => {
                let mut paint = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut paint);
                if !dc.is_null() {
                    FillRect(dc, &paint.rcPaint, state.canvas);
                }
                EndPaint(hwnd, &paint);
                0
            }
            WM_DRAWITEM if l != 0 => {
                state.draw(&*(l as *const DRAWITEMSTRUCT));
                1
            }
            _ => DefWindowProcW(hwnd, msg, w, l),
        }
    }
}

struct Window {
    state: Box<State>,
    font_resources: [HANDLE; 2],
    stage: String,
    metrics: String,
    meter: Meter,
    cancelling: bool,
    shown: bool,
}
impl Window {
    fn open(cancel: Arc<AtomicBool>) -> Result<Self> {
        // SAFETY: every Win32 argument is either a literal or a valid
        // thread-local structure. Partially initialized windows are RAII-owned.
        unsafe {
            let instance = GetModuleHandleW(null());
            let wc = WNDCLASSW {
                lpfnWndProc: Some(window_proc),
                hInstance: instance,
                lpszClassName: CLASS,
                hCursor: LoadCursorW(null_mut(), IDC_ARROW),
                hIcon: LoadIconW(instance, std::ptr::without_provenance(1)),
                ..Default::default()
            };
            check(RegisterClassW(&wc) as i32)?;
            let window = CreateWindowExW(
                WS_EX_COMPOSITED,
                CLASS,
                w!("LANMinecraft"),
                STYLE,
                0,
                0,
                336,
                200,
                null_mut(),
                null_mut(),
                instance,
                null(),
            );
            if window.is_null() {
                UnregisterClassW(CLASS, instance);
                return Err(io::Error::last_os_error().into());
            }
            let fonts: [&[u8]; 2] = [lm_fonts::REGULAR, lm_fonts::SEMIBOLD];
            let ui = Self {
                state: Box::new(State {
                    window,
                    canvas: CreateSolidBrush(CANVAS),
                    dpi: Cell::new(GetDpiForSystem().max(96)),
                    font: Cell::new(null_mut()),
                    heading: Cell::new(null_mut()),
                    percent: Cell::new(-1),
                    cancel,
                    retry: Cell::new(false),
                    failed: Cell::new(false),
                    resizing: Cell::new(false),
                }),
                font_resources: fonts.map(|f| {
                    let mut count = 0;
                    AddFontMemResourceEx(f.as_ptr().cast(), f.len() as u32, null(), &raw mut count)
                }),
                stage: String::new(),
                metrics: String::new(),
                meter: Meter::new(),
                cancelling: false,
                shown: false,
            };
            let state = &ui.state;
            ensure!(!state.canvas.is_null(), "Не удалось создать фон окна");
            let mut cursor = POINT::default();
            GetCursorPos(&mut cursor);
            let mut monitor = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            check(GetMonitorInfoW(
                MonitorFromPoint(cursor, MONITOR_DEFAULTTOPRIMARY),
                &mut monitor,
            ))?;
            let work = monitor.rcWork;
            for _ in 0..2 {
                let (width, height) = state.size();
                check(SetWindowPos(
                    window,
                    null_mut(),
                    (work.left + work.right - width) / 2,
                    (work.top + work.bottom - height) / 2,
                    width,
                    height,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                ))?;
                state.dpi.set(GetDpiForWindow(window).max(96));
            }
            let dark = 1_i32;
            DwmSetWindowAttribute(
                window,
                DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
                (&dark as *const i32).cast(),
                4,
            );
            for (id, text, style) in [
                (HEADING, w!("Подготавливаем первый запуск"), SS_LEFT),
                (STAGE, w!(""), SS_LEFT),
                (METRICS, w!(""), SS_LEFT),
                (TRACK, w!(""), SS_OWNERDRAW),
                (IDCANCEL, w!("Отмена"), WS_TABSTOP | BS_OWNERDRAW as u32),
                (IDRETRY, w!("Повторить"), WS_TABSTOP | BS_OWNERDRAW as u32),
            ] {
                let button = id == IDCANCEL || id == IDRETRY;
                let child = CreateWindowExW(
                    0,
                    if button { w!("BUTTON") } else { w!("STATIC") },
                    text,
                    WS_CHILD
                        | style
                        | if id == IDRETRY {
                            WS_DISABLED
                        } else {
                            WS_VISIBLE
                        },
                    0,
                    0,
                    0,
                    0,
                    window,
                    id as HMENU,
                    instance,
                    null(),
                );
                ensure!(!child.is_null(), "{}", io::Error::last_os_error());
            }
            SetWindowLongPtrW(window, GWLP_USERDATA, (&**state as *const State) as isize);
            state.fonts();
            state.layout();
            Ok(ui)
        }
    }

    fn render(&mut self, p: Progress, error: Option<&str>) -> Result<()> {
        let state = &self.state;
        let cancelling = state.cancel.load(Ordering::Acquire);
        let failed = error.is_some() && !cancelling;
        let stage = if cancelling {
            "Отменяем подготовку…"
        } else {
            error.unwrap_or(p.stage)
        };
        let (percent, metrics) = self.meter.sample(p, failed || cancelling);
        // SAFETY: all controls are local children of the still-owned window.
        unsafe {
            if stage != self.stage {
                check(SetWindowTextW(state.child(STAGE), wide(stage).as_ptr()))?;
                self.stage = stage.to_owned();
            }
            if metrics != self.metrics {
                check(SetWindowTextW(
                    state.child(METRICS),
                    wide(&metrics).as_ptr(),
                ))?;
                self.metrics = metrics;
            }
            if state.percent.replace(percent) != percent {
                let label = if percent < 0 {
                    String::new()
                } else {
                    format!("{percent}%")
                };
                check(SetWindowTextW(state.child(TRACK), wide(label).as_ptr()))?;
                InvalidateRect(state.child(TRACK), null(), 0);
            }
            if self.cancelling != cancelling {
                EnableWindow(state.child(IDCANCEL), i32::from(!cancelling));
                self.cancelling = cancelling;
            }
            let changed = state.failed.replace(failed) != failed;
            if changed {
                EnableWindow(state.child(IDRETRY), i32::from(failed));
                check(SetWindowPos(
                    state.child(IDRETRY),
                    null_mut(),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOSIZE
                        | SWP_NOMOVE
                        | SWP_NOZORDER
                        | SWP_NOACTIVATE
                        | if failed {
                            SWP_SHOWWINDOW
                        } else {
                            SWP_HIDEWINDOW
                        },
                ))?;
            }
            if !self.shown {
                check(SetWindowPos(
                    state.window,
                    null_mut(),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOMOVE | SWP_NOZORDER | SWP_SHOWWINDOW,
                ))?;
                UpdateWindow(state.window);
            }
            if !self.shown || changed {
                SetFocus(state.child(if failed { IDRETRY } else { IDCANCEL }));
                self.shown = true;
            }
        }
        Ok(())
    }
}
impl Drop for Window {
    fn drop(&mut self) {
        // SAFETY: detached callbacks cannot reach the allocation during
        // teardown. HFONTs are freed before unregistering the private faces.
        unsafe {
            SetWindowLongPtrW(self.state.window, GWLP_USERDATA, 0);
            DestroyWindow(self.state.window);
            UnregisterClassW(CLASS, GetModuleHandleW(null()));
            for obj in [
                self.state.font.get(),
                self.state.heading.get(),
                self.state.canvas,
            ] {
                if !obj.is_null() {
                    DeleteObject(obj);
                }
            }
            for face in self.font_resources {
                if !face.is_null() {
                    RemoveFontMemResourceEx(face);
                }
            }
        }
    }
}

fn pump(
    window: Option<&Window>,
    worker: Option<&thread::JoinHandle<Result<Prepared>>>,
    cancel: &AtomicBool,
) -> Result<()> {
    let handle = worker.map_or(null_mut(), AsRawHandle::as_raw_handle);
    // SAFETY: the optional thread remains owned through the wait. The UI
    // thread dispatches only its own queue and has no async WinHTTP callbacks.
    unsafe {
        let status = MsgWaitForMultipleObjectsEx(
            u32::from(worker.is_some()),
            &handle,
            if worker.is_some() { 100 } else { u32::MAX },
            QS_ALLINPUT,
            MWMO_INPUTAVAILABLE,
        );
        ensure!(status != WAIT_FAILED, "{}", io::Error::last_os_error());
        let mut msg = MSG::default();
        while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
            if msg.message == WM_QUIT {
                cancel.store(true, Ordering::Release);
                continue;
            }
            if let Some(ui) = window
                && IsDialogMessageW(ui.state.window, &msg) != 0
            {
                continue;
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    Ok(())
}

/// Wait for both verified components. A cancellation returns None, while an
/// unsafe cache or a structural error fails closed and does not offer Retry.
pub fn prepare_interactive(root: &Path) -> Result<Option<Prepared>> {
    run(root, |path, progress| prepare(path, progress))
}

fn run<F>(root: &Path, work: F) -> Result<Option<Prepared>>
where
    F: Fn(&Path, &mut crate::Notify<'_>) -> Result<Prepared> + Copy + Send + 'static,
{
    let cancel = Arc::new(AtomicBool::new(false));
    let mut ui: Option<Window> = None;
    loop {
        if let Some(window) = ui.as_mut() {
            window.render(CHECKING, None)?;
        }
        let latest = Arc::new(Mutex::new(None));
        let worker = {
            let root = root.to_owned();
            let latest = latest.clone();
            let cancel = cancel.clone();
            thread::Builder::new()
                .name("bootstrap".into())
                .spawn(move || {
                    work(&root, &mut |p| {
                        *latest.lock().unwrap_or_else(|e| e.into_inner()) = Some(p);
                        !cancel.load(Ordering::Acquire)
                    })
                })?
        };
        let mut snapshot = CHECKING;
        let result = (|| -> Result<()> {
            while !worker.is_finished() {
                pump(ui.as_ref(), Some(&worker), &cancel)?;
                let value = *latest.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(progress) = value
                    && !worker.is_finished()
                {
                    snapshot = progress;
                    if ui.is_none() {
                        ui = Some(Window::open(cancel.clone())?)
                    }
                    if let Some(window) = ui.as_mut() {
                        window.render(snapshot, None)?
                    }
                }
            }
            Ok(())
        })();
        if result.is_err() {
            cancel.store(true, Ordering::Release)
        }
        let finished = worker
            .join()
            .map_err(|_| anyhow::anyhow!("Сбой подготовки файлов"))?;
        result?;
        let snapshot = latest
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .unwrap_or(snapshot);
        if cancel.load(Ordering::Acquire) {
            cancel_partial(root, snapshot.stage)?;
            return Ok(None);
        }
        match finished {
            Ok(ready) => return Ok(Some(ready)),
            Err(e) if e.is::<Cancelled>() => return Ok(None),
            Err(e) => {
                let Some(text) = failure_text(&e) else {
                    return Err(e);
                };
                if ui.is_none() {
                    ui = Some(Window::open(cancel.clone())?)
                }
                let window = ui.as_mut().context("Не удалось показать окно подготовки")?;
                window.render(snapshot, Some(text))?;
                loop {
                    pump(Some(window), None, &cancel)?;
                    if cancel.load(Ordering::Acquire) {
                        cancel_partial(root, snapshot.stage)?;
                        return Ok(None);
                    }
                    if window.state.retry.replace(false) {
                        break;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_controls_preserve_bounds_fonts_and_commands_across_dpi_changes() -> Result<()> {
        let cancel = Arc::new(AtomicBool::new(false));
        let mut ui = Window::open(cancel.clone())?;
        // Keep the production HWND hidden. Never take the user's foreground.
        ui.shown = true;
        let p = Progress {
            stage: "Загружаем оформление",
            downloaded: 5,
            total: 10,
        };
        ui.render(p, None)?;
        assert_eq!(ui.state.percent.get(), 50);
        let hwnd = ui.state.window;
        // SAFETY: all messages target this fixture's UI thread, and the
        // suggested window rect remains valid until SendMessage returns.
        unsafe {
            for dpi in [96_u32, 120, 144, 192] {
                let mut r = RECT {
                    left: 0,
                    top: 0,
                    right: 1,
                    bottom: 1,
                };
                SendMessageW(
                    hwnd,
                    WM_DPICHANGED,
                    (dpi | (dpi << 16)) as usize,
                    (&raw mut r) as isize,
                );
                let mut client = RECT::default();
                check(GetClientRect(hwnd, &mut client))?;
                assert!(client.right >= scale(dpi, 336) && client.bottom >= scale(dpi, 200));
                for (id, height) in [
                    (HEADING, 28),
                    (STAGE, 40),
                    (METRICS, 20),
                    (TRACK, 8),
                    (IDCANCEL, 36),
                    (IDRETRY, 36),
                ] {
                    let child = ui.state.child(id);
                    let mut rect = RECT::default();
                    check(GetWindowRect(child, &mut rect))?;
                    assert_eq!(
                        rect.bottom - rect.top,
                        scale(dpi, height),
                        "DPI {dpi}, child {id}"
                    );
                    assert!(rect.right - rect.left <= client.right);
                    if id != TRACK {
                        let dc = GetDC(child);
                        let old = SelectObject(dc, SendMessageW(child, WM_GETFONT, 0, 0) as HFONT);
                        let mut weight = [0u8; 2];
                        let count = GetFontData(dc, 0x322f534f, 4, weight.as_mut_ptr().cast(), 2);
                        SelectObject(dc, old);
                        ReleaseDC(child, dc);
                        assert_eq!(count, 2);
                        assert_eq!(
                            u16::from_be_bytes(weight),
                            if id == HEADING { 600 } else { 400 }
                        );
                    }
                }
            }
            SendMessageW(hwnd, WM_COMMAND, IDRETRY as usize, 0);
            assert!(!ui.state.retry.get());
            ui.render(p, Some("Проверьте интернет"))?;
            SendMessageW(hwnd, WM_COMMAND, IDRETRY as usize, 0);
            assert!(ui.state.retry.get());
            ui.render(CHECKING, None)?;
            SendMessageW(hwnd, WM_CLOSE, 0, 0);
            assert!(cancel.load(Ordering::Acquire));
            ui.render(p, None)?;
            assert_eq!(ui.stage, "Отменяем подготовку…");
        }
        Ok(())
    }
    #[test]
    fn slow_transfer_meter_pauses_retries_and_resets_between_stages() {
        let mut meter = Meter::new();
        let sample = |downloaded| Progress {
            stage: "Оформление",
            downloaded,
            total: 4096,
        };
        assert_eq!(
            meter.sample(sample(0), false),
            (0, "0% · 0 КБ / 4 КБ · 0 КБ/с".into())
        );
        // Use a controlled elapsed interval. No sleeping, network or HWND.
        meter.at = Instant::now() - Duration::from_secs(2);
        let (percent, text) = meter.sample(sample(2048), false);
        assert_eq!(percent, 50);
        assert!(text.starts_with("50% · 2 КБ / 4 КБ · "));
        assert!(meter.speed > 0. && meter.speed <= 1024.);
        assert_eq!(
            meter.sample(sample(2048), true).1,
            "50% · 2 КБ / 4 КБ · 0 КБ/с"
        );
        meter.at = Instant::now() - Duration::from_secs(1);
        assert_eq!(meter.sample(sample(4096), false).0, 100);
        assert!(meter.speed > 0.);
        assert_eq!(meter.sample(sample(1024), false).0, 25);
        assert_eq!(meter.speed, 0.);
        assert_eq!(meter.sample(CHECKING, false), (-1, String::new()));
        assert_eq!(meter.last, CHECKING.downloaded);
    }

    #[test]
    fn native_labels_and_layout_match_558() {
        assert_eq!(amount(1572864.0), "1,5 МБ");
        assert_eq!(amount(2048.0), "2 КБ");
        assert_eq!(
            Meter::new()
                .sample(
                    Progress {
                        stage: "x",
                        downloaded: 512,
                        total: 2048
                    },
                    false
                )
                .0,
            25
        );
        for (dpi, width, height) in [
            (96, 336, 200),
            (120, 420, 250),
            (144, 504, 300),
            (192, 672, 400),
        ] {
            assert_eq!((scale(dpi, 336), scale(dpi, 200)), (width, height));
        }
    }
    #[test]
    fn only_network_and_ordinary_io_errors_allow_retry() {
        assert!(failure_text(&anyhow::anyhow!("unsafe path")).is_none());
        assert!(
            failure_text(&anyhow::Error::from(io::Error::from_raw_os_error(112)))
                .unwrap()
                .contains("места")
        );
        assert!(
            failure_text(&anyhow::Error::from(io::Error::from_raw_os_error(5)))
                .unwrap()
                .contains("доступа")
        );
    }
}
