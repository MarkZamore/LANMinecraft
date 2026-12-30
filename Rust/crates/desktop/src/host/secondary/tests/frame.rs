//! Exercise the window procedure without making a window visible or active.
use super::*;

pub(super) struct ThreadDpi(DPI_AWARENESS_CONTEXT);
impl ThreadDpi {
    pub(super) fn per_monitor() -> Self {
        let previous =
            unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        assert!(!previous.0.is_null());
        Self(previous)
    }
}
impl Drop for ThreadDpi {
    fn drop(&mut self) {
        unsafe {
            SetThreadDpiAwarenessContext(self.0);
        }
    }
}

fn xy(x: i32, y: i32) -> LPARAM {
    LPARAM(((x as u16 as u32) | ((y as u16 as u32) << 16)) as isize)
}

fn frame(hwnd: HWND) -> WinResult<RECT> {
    let mut rect = RECT::default();
    unsafe {
        GetWindowRect(hwnd, &mut rect)?;
    }
    Ok(rect)
}

unsafe extern "system" fn collect(
    monitor: HMONITOR,
    _: HDC,
    _: *mut RECT,
    input: LPARAM,
) -> windows::core::BOOL {
    // EnumDisplayMonitors calls back synchronously while screens is borrowed.
    unsafe {
        (*(input.0 as *mut Vec<HMONITOR>)).push(monitor);
    }
    true.into()
}

pub(super) fn monitor_roundtrip(hwnd: HWND, host: &RefCell<Host>) -> WinResult<()> {
    unsafe {
        let initial_popup = host
            .borrow()
            .popup
            .as_ref()
            .map(|list| list.test_geometry().0);
        let mut screens = Vec::<HMONITOR>::new();
        EnumDisplayMonitors(
            None,
            None,
            Some(collect),
            LPARAM(std::ptr::from_mut(&mut screens) as isize),
        )
        .ok()?;
        let initial = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut dpis = vec![GetDpiForWindow(hwnd)];
        for monitor in screens
            .into_iter()
            .filter(|m| *m != initial)
            .chain([initial])
        {
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            GetMonitorInfoW(monitor, &mut info).ok()?;
            let mut dx = 0;
            let mut dy = 0;
            GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dx, &mut dy)?;
            let work = info.rcWork;
            let width = (820 * dx as i32 / 96).min(work.right - work.left);
            let height = (560 * dy as i32 / 96).min(work.bottom - work.top);
            let y = work.top + (work.bottom - work.top - height) / 2;
            let center = work.left + (work.right - work.left - width) / 2;
            let mut anchor_offset = None;
            for x in [center, work.left, work.right - width] {
                SetWindowPos(
                    hwnd,
                    None,
                    x,
                    y,
                    width,
                    height,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                )?;
                assert_eq!(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), monitor);
                assert!(!IsWindowVisible(hwnd).as_bool());
                assert_eq!(GetDpiForWindow(hwnd), dx);
                SendMessageW(hwnd, WM_PAINT, None, None);
                let state = host.borrow();
                assert_eq!(state.canvas.as_ref().unwrap().scale, dx as f32 / 96.);
                if let Some(initial_popup) = initial_popup {
                    let (list, expected, scale) = state.popup.as_ref().unwrap().test_geometry();
                    assert_eq!(initial_popup, list);
                    assert_eq!(GetWindow(list, GW_OWNER)?, hwnd);
                    assert!(!IsWindowVisible(list).as_bool());
                    assert_eq!(MonitorFromWindow(list, MONITOR_DEFAULTTONEAREST), monitor);
                    let actual = frame(list)?;
                    assert_eq!(actual, expected);
                    // Translation along an unclipped edge must follow the
                    // owner, even when only one monitor is present on CI.
                    let mut origin = POINT::default();
                    ClientToScreen(hwnd, &mut origin).ok()?;
                    if actual.left > work.left && actual.right < work.right {
                        let mut client = RECT::default();
                        GetClientRect(hwnd, &mut client)?;
                        let delta = actual.left - origin.x;
                        if let Some((previous_width, previous_offset)) = anchor_offset
                            && previous_width == client.right
                        {
                            assert_eq!(previous_offset, delta);
                        }
                        anchor_offset = Some((client.right, delta));
                    }
                    assert!(actual.left >= work.left && actual.right <= work.right);
                    assert!(actual.top >= work.top && actual.bottom <= work.bottom);
                    assert!(actual.bottom - actual.top <= (280. * scale).ceil() as i32);
                    assert_eq!(scale, dx as f32 / 96.);
                    assert_eq!(state.ui.visible_selection(), Some("22"));
                } else {
                    break;
                }
            }
            dpis.push(dx);
        }
        eprintln!("Screen round trip GetDpiForWindow: {dpis:?}");
    }
    Ok(())
}

pub(super) fn verify(hwnd: HWND, host: &RefCell<Host>, updates: &Sender<Model>) -> WinResult<()> {
    unsafe {
        let send = |message: u32, w: usize, l: LPARAM| {
            SendMessageW(hwnd, message, Some(WPARAM(w)), Some(l))
        };
        let paint = || {
            send(WM_PAINT, 0, LPARAM(0));
        };
        assert!(!IsWindowVisible(hwnd).as_bool());
        let style = WINDOW_STYLE(GetWindowLongPtrW(hwnd, GWL_STYLE) as u32);
        assert!(style.contains(WS_THICKFRAME | WS_MAXIMIZEBOX | WS_CAPTION | WS_SYSMENU));
        let dpi = GetDpiForWindow(hwnd);
        let scale = dpi as f32 / 96.;
        let px = |dip: f32| (dip * scale).ceil() as i32;
        let mut limits = MINMAXINFO::default();
        send(
            WM_GETMINMAXINFO,
            0,
            LPARAM(std::ptr::from_mut(&mut limits) as isize),
        );
        assert_eq!(
            limits.ptMinTrackSize,
            POINT {
                x: px(820.),
                y: px(560.)
            }
        );
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        GetMonitorInfoW(monitor, &mut info).ok()?;
        let work = info.rcWork;
        let flags = SWP_NOZORDER | SWP_NOACTIVATE;
        let work_width = work.right - work.left;
        let work_height = work.bottom - work.top;
        let mut width = (work_width / 2).max(limits.ptMinTrackSize.x);
        let mut height = work_height.max(limits.ptMinTrackSize.y);
        if width > work_width || height > work_height {
            // A high-DPI desktop can be smaller than the minimum in DIPs.
            // Measure the OS-enforced size before testing both edge positions.
            SetWindowPos(hwnd, None, work.left, work.top, width, height, flags)?;
            let actual = frame(hwnd)?;
            width = actual.right - actual.left;
            height = actual.bottom - actual.top;
            assert!(width >= work_width.min(limits.ptMinTrackSize.x));
            assert!(height >= work_height.min(limits.ptMinTrackSize.y));
        }
        for x in [work.left, work.right - width] {
            SetWindowPos(hwnd, None, x, work.top, width, height, flags)?;
            paint();
            let bounds = frame(hwnd)?;
            assert_eq!(
                (bounds.left, bounds.top, bounds.right, bounds.bottom),
                (x, work.top, x + width, work.top + height)
            );
            assert!(host.borrow().error.is_none());
        }
        let bounds = frame(hwnd)?;
        let center = (bounds.left + bounds.right) / 2;
        let caption = send(WM_NCHITTEST, 0, xy(center, bounds.top + px(19.))).0 as u32;
        let left = send(
            WM_NCHITTEST,
            0,
            xy(bounds.left + 1, (bounds.top + bounds.bottom) / 2),
        )
        .0 as u32;
        eprintln!(
            "Hidden HWND: {dpi} dpi, {} monitors, caption={caption}, left edge={left}",
            GetSystemMetrics(SM_CMONITORS)
        );
        assert_eq!(caption, HTCAPTION);
        assert_eq!(left, HTLEFT);
        let max = send(
            WM_NCHITTEST,
            0,
            xy(bounds.right - px(69.), bounds.top + px(19.)),
        )
        .0 as u32;
        let max = if max == HTMAXBUTTON {
            max
        } else {
            // Non-default caption themes can use different button widths.
            (bounds.left + width / 2..bounds.right)
                .rev()
                .step_by(4)
                .map(|x| send(WM_NCHITTEST, 0, xy(x, bounds.top + px(19.))).0 as u32)
                .find(|&code| code == HTMAXBUTTON)
                .unwrap_or(max)
        };
        eprintln!(
            "System maximize button hit code: {max}, edge rectangle {width}x{height}, work width {}",
            work.right - work.left
        );
        assert_eq!(max, HTMAXBUTTON);
        monitor_roundtrip(hwnd, host)?;
        // A synthetic DPI change doesn't expand the virtual desktop. User32
        // limits oversized SetWindowPos requests to the system tracking size.
        // Exercise the small Actions desktop even when running on a big screen.
        let compact = RECT {
            right: work.right.min(work.left + 1024),
            bottom: work.bottom.min(work.top + 720),
            ..work
        };
        for area in [compact, work] {
            for target in [96usize, 120, 144, 192, dpi as usize] {
                let factor = target as f32 / 96.;
                let suggested = RECT {
                    right: area.right.min(area.left + (900. * factor) as i32),
                    bottom: area.bottom.min(area.top + (640. * factor) as i32),
                    ..area
                };
                // Several DPIs can fill the same work area. Ensure that an
                // ignored message would still fail the exact bounds assertion.
                SetWindowPos(
                    hwnd,
                    None,
                    area.left + 1,
                    area.top + 1,
                    0,
                    0,
                    flags | SWP_NOSIZE,
                )?;
                let mut message_rect = suggested;
                send(
                    WM_DPICHANGED,
                    target | (target << 16),
                    LPARAM(std::ptr::from_mut(&mut message_rect) as isize),
                );
                assert_eq!(
                    frame(hwnd)?,
                    suggested,
                    "target {target} DPI, area {area:?}"
                );
                // GetDpiForWindow still reports the physical monitor's DPI.
                host.borrow_mut().paint(hwnd, factor)?;
                assert_eq!(host.borrow().canvas.as_ref().unwrap().scale, factor);
                assert!(!IsWindowVisible(hwnd).as_bool());
            }
        }
        host.borrow_mut().ui.motion = false;
        host.borrow_mut().ui.update(Model {
            changelog: (1..=558)
                .rev()
                .map(|n| (format!("Версия {n}"), format!("Запись {n}.")))
                .collect(),
            ..Default::default()
        });
        paint();
        let (area, offset, count) = host.borrow().ui.history_viewport();
        assert_eq!((offset, count), (0., 50));
        let mut point = POINT {
            x: px(area.x + 12.),
            y: px(area.y + 12.),
        };
        ClientToScreen(hwnd, &mut point).ok()?;
        let wheel = |delta: i16| {
            send(
                WM_MOUSEWHEEL,
                (delta as u16 as usize) << 16,
                xy(point.x, point.y),
            );
        };
        wheel(-120);
        assert_eq!(host.borrow().ui.history_viewport().1, 36.);
        wheel(60);
        assert_eq!(host.borrow().ui.history_viewport().1, 18.);
        wheel(60);
        assert_eq!(host.borrow().ui.history_viewport().1, 0.);
        for page in 2..=6 {
            wheel(-120 * 90);
            paint();
            assert_eq!(host.borrow().ui.history_viewport().2, page * 50);
        }
        let (_, deep, shown) = host.borrow().ui.history_viewport();
        assert!(deep > 10000.);
        updates
            .send(Model {
                changelog: (1..=560)
                    .rev()
                    .map(|n| (format!("Версия {n}"), format!("Запись {n}.")))
                    .collect(),
                ..Default::default()
            })
            .unwrap();
        send(WM_TIMER, 1, LPARAM(0));
        paint();
        let (_, restored, rows) = host.borrow().ui.history_viewport();
        assert_eq!(host.borrow().ui.model.changelog.len(), 560);
        assert_eq!(restored, deep);
        assert_eq!(rows, shown);
        host.borrow_mut().ui.focus_report();
        paint();
        send(WM_IME_CHAR, 'Ж' as usize, LPARAM(1));
        let mut committed = MSG::default();
        while PeekMessageW(&mut committed, Some(hwnd), WM_CHAR, WM_CHAR, PM_REMOVE).as_bool() {
            DispatchMessageW(&committed);
        }
        for ch in "🪨".encode_utf16() {
            send(WM_CHAR, ch as usize, LPARAM(1));
        }
        assert_eq!(host.borrow().ui.draft, "Ж🪨");
        // Losing the low UTF-16 surrogate must not eat the next ordinary key.
        send(WM_CHAR, 0xd800, LPARAM(1));
        send(WM_CHAR, '!' as usize, LPARAM(1));
        assert_eq!(host.borrow().ui.draft, "Ж🪨!");
        send(WM_CHAR, 0xd800, LPARAM(1));
        send(WM_KILLFOCUS, 0, LPARAM(0));
        assert!(host.borrow().surrogate.is_none());
        assert!(!IsWindowVisible(hwnd).as_bool());
        host.borrow_mut().ui.motion = true;
    }
    Ok(())
}
