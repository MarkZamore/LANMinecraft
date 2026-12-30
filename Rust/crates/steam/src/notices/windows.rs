use super::{Display, Session};
use windows_sys::Win32::{
    Foundation::{CloseHandle, FILETIME, RECT},
    Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow},
    System::Threading::{GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
    UI::{
        HiDpi::GetDpiForWindow,
        WindowsAndMessaging::{
            GWL_STYLE, GetForegroundWindow, GetWindowLongPtrW, GetWindowRect,
            GetWindowThreadProcessId, IsIconic, IsWindowVisible, WS_CAPTION,
        },
    },
};

pub(super) fn started(pid: u32) -> Option<i64> {
    // SAFETY: PID comes from window/session metadata. We own this query-only
    // handle until CloseHandle and supply writable FILETIME outputs.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return None;
        }
        let [mut start, mut end, mut kernel, mut user] = [FILETIME::default(); 4];
        let ok = GetProcessTimes(h, &mut start, &mut end, &mut kernel, &mut user);
        CloseHandle(h);
        if ok == 0 || end.dwHighDateTime != 0 || end.dwLowDateTime != 0 {
            return None;
        }
        // FILETIME is in 100 ns ticks since 1601, DateTime uses year 1.
        let ticks = (i64::from(start.dwHighDateTime) << 32) | i64::from(start.dwLowDateTime);
        ticks.checked_add(504_911_232_000_000_000)
    }
}
fn fullscreen(area: RECT, window: RECT, caption: bool) -> bool {
    !caption
        && area.left < area.right
        && area.top < area.bottom
        && area.left.abs_diff(window.left) <= 1
        && area.right.abs_diff(window.right) <= 1
        && area.top.abs_diff(window.top) <= 1
        && area.bottom.abs_diff(window.bottom) <= 1
}
pub(super) fn foreground() -> Option<Display> {
    // SAFETY: all Win32 outputs are stack objects, window and monitor handles
    // are borrowed. On failure leave delivery to the ordinary desktop toast.
    unsafe {
        let hwnd = GetForegroundWindow();
        let mut pid = 0;
        if hwnd.is_null()
            || IsWindowVisible(hwnd) == 0
            || IsIconic(hwnd) != 0
            || GetWindowThreadProcessId(hwnd, &mut pid) == 0
            || pid == 0
        {
            return None;
        }
        let mut window = RECT::default();
        let mut monitor = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let handle = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let caption = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32 & WS_CAPTION != 0;
        if handle.is_null()
            || GetMonitorInfoW(handle, &mut monitor) == 0
            || GetWindowRect(hwnd, &mut window) == 0
            || !fullscreen(monitor.rcMonitor, window, caption)
        {
            return None;
        }
        let started_utc_ticks = started(pid)?;
        let dpi = GetDpiForWindow(hwnd);
        let scale = if (48..=384).contains(&dpi) {
            f64::from(dpi) / 96.0
        } else {
            1.0
        };
        Some(Display {
            session: Session {
                process_id: pid,
                started_utc_ticks,
            },
            scale,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fullscreen_tolerates_one_pixel_but_rejects_maximized_caption() {
        let area = RECT {
            left: -1920,
            right: 0,
            top: -250,
            bottom: 830,
        };
        assert!(fullscreen(area, RECT { top: -251, ..area }, false));
        assert!(!fullscreen(area, RECT { top: -252, ..area }, false));
        assert!(!fullscreen(area, area, true));
    }
    #[test]
    fn timestamps_use_dotnet_epoch() {
        let ticks = started(std::process::id()).unwrap();
        let now = chrono::Utc::now().timestamp_micros() * 10 + 621_355_968_000_000_000;
        assert!((0..=600_000_000).contains(&(now - ticks)));
    }
}
