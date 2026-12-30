//! Windows coordinates are physical pixels and include the system frame.
use crate::store::{json_file, write_json};
use lm_io::safe_join;
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{HWND, POINT, RECT},
    Graphics::Gdi::*,
    UI::{HiDpi::*, WindowsAndMessaging::*},
};

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct Saved {
    cache_generation: u32,
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    maximized: bool,
}
impl Saved {
    fn rect(self) -> RECT {
        RECT {
            left: self.left,
            top: self.top,
            right: self.right,
            bottom: self.bottom,
        }
    }
}
fn valid(r: RECT) -> bool {
    r.right.saturating_sub(r.left) >= 320 && r.bottom.saturating_sub(r.top) >= 200
}
fn path(root: &Path) -> Option<PathBuf> {
    safe_join(root, Path::new("Personal/minecraft-window-placement.json")).ok()
}
fn load(root: &Path) -> Option<Saved> {
    let saved: Saved = serde_json::from_value(json_file(&path(root)?, 32 << 10).ok()?).ok()?;
    (saved.cache_generation == 1 && valid(saved.rect())).then_some(saved)
}
fn area(saved: Option<Saved>) -> Option<(RECT, RECT, u32)> {
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let mut dpi = 96;
    let mut y = 96;
    // SAFETY: monitor queries only read the provided rectangle, and write into sized stack outputs.
    unsafe {
        let mon = if let Some(s) = saved {
            MonitorFromRect(&s.rect(), MONITOR_DEFAULTTONEAREST)
        } else {
            MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY)
        };
        if mon.is_null() || GetMonitorInfoW(mon, &mut info) == 0 {
            return None;
        }
        if GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dpi, &mut y) < 0 {
            dpi = 96;
        }
    }
    let bounds = fit(info.rcWork, saved)?;
    Some((info.rcWork, bounds, dpi))
}
fn fit(a: RECT, saved: Option<Saved>) -> Option<RECT> {
    if !valid(a) {
        return None;
    }
    let mut r = saved.map_or(a, Saved::rect);
    let w = r.right.saturating_sub(r.left).min(a.right - a.left);
    let h = r.bottom.saturating_sub(r.top).min(a.bottom - a.top);
    r.left = r.left.clamp(a.left, a.right - w);
    r.top = r.top.clamp(a.top, a.bottom - h);
    r.right = r.left + w;
    r.bottom = r.top + h;
    Some(r)
}
pub fn startup(root: &Path) -> Option<(u32, u32)> {
    let saved = load(root);
    let (work, normal, dpi) = area(saved)?;
    startup_client(work, normal, dpi, saved.is_some_and(|s| s.maximized))
}
fn startup_client(work: RECT, normal: RECT, dpi: u32, maximized: bool) -> Option<(u32, u32)> {
    let bounds = if maximized { work } else { normal };
    let mut frame = RECT::default();
    // SAFETY: Win32 receives a live writable RECT.
    unsafe {
        AdjustWindowRectExForDpi(&mut frame, WS_OVERLAPPEDWINDOW, 0, WS_EX_APPWINDOW, dpi);
    }
    let w = bounds.right - bounds.left - frame.right + frame.left;
    let h = bounds.bottom - bounds.top - frame.bottom + frame.top;
    (w >= 320 && h >= 200).then_some((w as u32, h as u32))
}
struct Scan {
    pid: u32,
    visible: bool,
    score: i64,
    hwnd: HWND,
}
unsafe extern "system" fn inspect(hwnd: HWND, data: isize) -> i32 {
    // SAFETY: EnumWindows calls this synchronously, passing the caller's live Scan.
    unsafe {
        let scan = &mut *(data as *mut Scan);
        let mut pid = 0;
        if IsWindowVisible(hwnd) == 0
            || GetWindowThreadProcessId(hwnd, &mut pid) == 0
            || pid != scan.pid
        {
            return 1;
        }
        scan.visible = true;
        let mut bounds = RECT::default();
        if !GetWindow(hwnd, GW_OWNER).is_null()
            || GetWindowRect(hwnd, &mut bounds) == 0
            || !valid(bounds)
        {
            return 1;
        }
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
        if style & WS_POPUP != 0 || style & (WS_CAPTION | WS_THICKFRAME) == 0 {
            return 1;
        }
        let mut text = [0; 256];
        let n = GetClassNameW(hwnd, text.as_mut_ptr(), 256).clamp(0, 255) as usize;
        let class = String::from_utf16_lossy(&text[..n]).to_ascii_uppercase();
        let renderer = class == "GLFW30" || class.starts_with("SDL") || class.starts_with("LWJGL");
        let n = GetWindowTextW(hwnd, text.as_mut_ptr(), 256).clamp(0, 255) as usize;
        let mc = String::from_utf16_lossy(&text[..n])
            .to_ascii_lowercase()
            .contains("minecraft");
        if !renderer && !mc {
            return 1;
        }
        let score = i64::from(bounds.right.saturating_sub(bounds.left))
            * i64::from(bounds.bottom.saturating_sub(bounds.top))
            + if renderer { 2_000_000_000 } else { 0 }
            + if mc { 1_000_000_000 } else { 0 };
        if score > scan.score {
            scan.score = score;
            scan.hwnd = hwnd;
        }
    }
    1
}
pub struct Tracker {
    root: PathBuf,
    saved: Option<Saved>,
    last: Option<Saved>,
    since: Instant,
    restored: usize,
    dirty: bool,
}
fn restore_request(bounds: RECT, maximized: bool) -> WINDOWPLACEMENT {
    WINDOWPLACEMENT {
        length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
        // The JVM can be writing to the pipes drained by our runtime while
        // its window thread is busy. Never wait for that thread here.
        flags: WPF_ASYNCWINDOWPLACEMENT,
        showCmd: if maximized { 3 } else { 1 },
        rcNormalPosition: bounds,
        ..Default::default()
    }
}

impl Tracker {
    pub fn new(root: &Path) -> Self {
        let saved = load(root);
        Self {
            root: root.into(),
            saved,
            last: saved,
            since: Instant::now(),
            restored: 0,
            dirty: false,
        }
    }
    fn save(&mut self) {
        if self.dirty
            && let Some(path) = path(&self.root)
            && let Some(s) = self.last
            && write_json(&path, &serde_json::json!(s)).is_ok()
        {
            self.dirty = false;
        }
    }
    pub fn tick(&mut self, pid: u32) -> bool {
        let mut scan = Scan {
            pid,
            visible: false,
            score: 0,
            hwnd: std::ptr::null_mut(),
        };
        let mut w = WINDOWPLACEMENT {
            length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
            ..Default::default()
        };
        // SAFETY: EnumWindows returns before scan is dropped, and writes only via inspect.
        unsafe {
            if EnumWindows(Some(inspect), (&mut scan as *mut Scan) as isize) == 0 {
                // Missing evidence cannot authorise the shutdown watchdog.
                return true;
            }
            let hwnd = scan.hwnd;
            if hwnd.is_null() || GetWindowPlacement(hwnd, &mut w) == 0 {
                return scan.visible;
            }
            if self.restored != hwnd as usize
                && let Some(s) = self.saved
                && let Some((_, bounds, _)) = area(Some(s))
            {
                let request = restore_request(bounds, s.maximized);
                if SetWindowPlacement(hwnd, &request) != 0 {
                    self.restored = hwnd as usize;
                }
                return true;
            }
        }
        let r = w.rcNormalPosition;
        if valid(r) {
            let saved = Saved {
                cache_generation: 1,
                left: r.left,
                top: r.top,
                right: r.right,
                bottom: r.bottom,
                maximized: w.showCmd == 3
                    || matches!(w.showCmd, 2 | 6 | 7 | 11) && w.flags & 2 != 0,
            };
            if self.last != Some(saved) {
                self.last = Some(saved);
                self.since = Instant::now();
                self.dirty = true;
            } else if self.since.elapsed() >= Duration::from_secs(1) {
                self.save();
            }
        }
        scan.visible
    }
}
impl Drop for Tracker {
    fn drop(&mut self) {
        self.save();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saved(left: i32, top: i32, width: i32, height: i32) -> Saved {
        Saved {
            cache_generation: 1,
            left,
            top,
            right: left + width,
            bottom: top + height,
            maximized: false,
        }
    }
    fn position(rect: RECT) -> (i32, i32, i32, i32) {
        (rect.left, rect.top, rect.right, rect.bottom)
    }
    fn dimensions(rect: RECT) -> (i32, i32) {
        (rect.right - rect.left, rect.bottom - rect.top)
    }
    #[test]
    fn restore_posts_to_busy_game_thread_for_both_window_states() {
        let rect = saved(-1200, 25, 900, 650).rect();
        for (maximized, show) in [(true, 3), (false, 1)] {
            let request = restore_request(rect, maximized);
            assert_eq!(request.flags, WPF_ASYNCWINDOWPLACEMENT);
            assert_eq!(request.showCmd, show);
            assert_eq!(position(request.rcNormalPosition), position(rect));
            assert_eq!(
                request.length as usize,
                std::mem::size_of::<WINDOWPLACEMENT>()
            );
        }
    }
    #[test]
    fn missing_display_and_relocated_taskbar_fit_the_nearest_work_area() {
        let game = saved(2800, -450, 800, 600);
        let left = saved(-1880, 36, 1880, 1044).rect();
        assert_eq!(position(fit(left, Some(game)).unwrap()), (-800, 36, 0, 636));
        let smaller = saved(48, 0, 720, 540).rect();
        assert_eq!(
            position(fit(smaller, Some(game)).unwrap()),
            position(smaller)
        );
        assert!(fit(saved(0, 0, 319, 200).rect(), Some(game)).is_none());
        // Resolve a saved position beyond the entire current virtual desktop
        // through MonitorFromRect, without disconnecting a physical display.
        let far = saved(-100_000, -100_000, 800, 600);
        let (work, normal, _) = area(Some(far)).unwrap();
        assert_eq!((normal.left, normal.top), (work.left, work.top));
        assert_eq!(
            dimensions(normal),
            (
                800.min(work.right - work.left),
                600.min(work.bottom - work.top)
            )
        );
    }
    #[test]
    fn startup_client_excludes_the_system_frame_and_preserves_normal_bounds() {
        let work = saved(-1920, 40, 1920, 1040).rect();
        let normal = fit(work, Some(saved(-1100, 90, 800, 600))).unwrap();
        let first = fit(work, None).unwrap();
        for dpi in [96, 120, 144, 192] {
            for (rect, maximized, expected) in [
                (first, false, (1920, 1040)),
                (normal, false, (800, 600)),
                (normal, true, (1920, 1040)),
            ] {
                let (w, h) = startup_client(work, rect, dpi, maximized).unwrap();
                let mut expanded = RECT {
                    right: w as i32,
                    bottom: h as i32,
                    ..Default::default()
                };
                // SAFETY: Apply the decorated game style to a writable local client rectangle.
                let ok = unsafe {
                    AdjustWindowRectExForDpi(
                        &mut expanded,
                        WS_OVERLAPPEDWINDOW,
                        0,
                        WS_EX_APPWINDOW,
                        dpi,
                    )
                };
                assert_ne!(ok, 0);
                assert_eq!(dimensions(expanded), expected);
            }
        }
    }
}
